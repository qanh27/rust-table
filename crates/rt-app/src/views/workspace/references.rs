//! Row detail's "Referenced by": each key into the active row's table,
//! with how many rows point at that row, counted while the panel is open.

use super::*;
use crate::model::effects::{self, Count};
use rt_sql::relations::Link;

/// How long the counts may take; past it they show "couldn't count".
const COUNT_TIME: std::time::Duration = std::time::Duration::from_secs(3);

/// The keys into one row, and their counts.
pub(super) struct Referenced {
    /// The table tab's key and the row's key: a selection that moves
    /// elsewhere counts again.
    tab: String,
    row: Vec<rt_service::KeyValue>,
    /// The row's values, by column (for the lines' filters).
    values: Vec<(String, String)>,
    lines: Vec<(Link, Count)>,
    jobs: Vec<rt_service::JobId>,
}

/// The active row of the table tab in front, with what counting needs.
struct Row {
    tab: String,
    key: Vec<rt_service::KeyValue>,
    values: Vec<(String, String)>,
    table: rt_core::TableRef,
    handle: rt_service::ConnectionHandle,
    database: String,
}

impl WorkspaceWindow {
    /// Row detail's "Referenced by" lines for the tab in front (tests).
    pub fn referenced_by(&self) -> Vec<String> {
        self.browsing_key()
            .map(|k| self.referenced_lines(&k))
            .unwrap_or_default()
    }

    /// The lines for the row detail panel of tab `key`.
    pub(super) fn referenced_lines(&self, key: &str) -> Vec<String> {
        let Some(r) = self.referenced.as_ref().filter(|r| r.tab == key) else {
            return Vec::new();
        };
        r.lines
            .iter()
            .map(|(link, count)| {
                let twice = r
                    .lines
                    .iter()
                    .filter(|(l, _)| l.child == link.child)
                    .count()
                    > 1;
                effects::referenced_line(link, twice, *count)
            })
            .collect()
    }

    /// Counts what points at the active row, when row detail is open and
    /// the row is another than the one counted.
    pub(super) fn refresh_referenced(&mut self, cx: &mut Context<Self>) {
        let wanted = self.detail.then(|| self.referenced_row(cx)).flatten();
        let same = match (&wanted, &self.referenced) {
            (Some(w), Some(r)) => r.tab == w.tab && r.row == w.key,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.stop_referenced(cx);
        let Some(Row {
            tab,
            key: row,
            values,
            table,
            handle,
            database,
        }) = wanted
        else {
            cx.notify();
            return;
        };
        self.referenced = Some(Referenced {
            tab: tab.clone(),
            row: row.clone(),
            values,
            lines: Vec::new(),
            jobs: Vec::new(),
        });
        cx.spawn(async move |this, cx| {
            let request = CatalogRequest::Relations { database };
            let cached = cx.update(|cx| {
                cx.try_global::<Backend>()
                    .and_then(|b| b.service.cached(handle, &request))
            });
            let relations = match cached {
                Some(CatalogData::Relations(r)) => r,
                _ => {
                    let events = cx.update(|cx| cx.global::<Backend>().load(handle, request));
                    match catalog(&events).await {
                        Ok(CatalogData::Relations(r)) => r,
                        _ => return,
                    }
                }
            };
            let links: Vec<Link> = effects::delete_reach(&relations, &table, 1)
                .into_iter()
                .filter_map(|r| r.links.into_iter().next())
                .collect();
            let watching = this.update(cx, |this, cx| {
                let r = this
                    .referenced
                    .as_mut()
                    .filter(|r| r.tab == tab && r.row == row)?;
                let b = cx.try_global::<Backend>()?;
                let mut watching = Vec::new();
                for link in links {
                    let read = rt_service::Read::Reached {
                        links: vec![link.clone()],
                        keys: vec![row.clone()],
                    };
                    let job = b.service.fetch(handle, read);
                    r.jobs.push(job);
                    watching.push(b.watch(job));
                    r.lines.push((link, Count::Counting));
                }
                cx.notify();
                Some(watching)
            });
            let Ok(Some(watching)) = watching else { return };
            let late = this.clone();
            let (late_tab, late_row) = (tab.clone(), row.clone());
            cx.spawn(async move |cx| {
                cx.background_executor().timer(COUNT_TIME).await;
                let _ = late.update(cx, |this, cx| {
                    let Some(r) = this
                        .referenced
                        .as_mut()
                        .filter(|r| r.tab == late_tab && r.row == late_row)
                    else {
                        return;
                    };
                    for (_, count) in &mut r.lines {
                        if *count == Count::Counting {
                            *count = Count::Unknown;
                        }
                    }
                    if let Some(b) = cx.try_global::<Backend>() {
                        for &job in &r.jobs {
                            b.service.cancel(job);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            for (i, events) in watching.into_iter().enumerate() {
                let rows = fetch(&events)
                    .await
                    .ok()
                    .and_then(|f| f.rows().first()?.first()?.as_text()?.parse::<u64>().ok());
                let _ = this.update(cx, |this, cx| {
                    let Some(r) = this
                        .referenced
                        .as_mut()
                        .filter(|r| r.tab == tab && r.row == row)
                    else {
                        return;
                    };
                    if let Some((_, count)) = r.lines.get_mut(i)
                        && *count == Count::Counting
                    {
                        *count = rows.map_or(Count::Unknown, Count::Rows);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// Drops the counts, cancelling those still running.
    fn stop_referenced(&mut self, cx: &mut Context<Self>) {
        if let (Some(r), Some(b)) = (self.referenced.take(), cx.try_global::<Backend>()) {
            for job in r.jobs {
                b.service.cancel(job);
            }
        }
    }

    /// The active row of the table tab in front, if it has a key.
    fn referenced_row(&self, cx: &App) -> Option<Row> {
        let key = self.browsing_key()?;
        let c = self.ws.current()?;
        // Documents have no foreign keys to be referenced by.
        c.dialect()?;
        let table = c.table_ref(c.browsing()?);
        let handle = c.handle()?;
        let database = table
            .database
            .clone()
            .or_else(|| c.catalog.database.clone())?;
        let tv = self.tables.get(&key)?;
        let schema = tv.schema.as_ref()?;
        let order = tv.order.as_ref().filter(|o| !o.is_empty())?;
        let dg = tv.grid.as_ref()?.read(cx).delegate();
        let data = dg.data();
        let (r, _) = dg.active_cell()?;
        let values = data.rows.get(r)?;
        let row = order
            .iter()
            .map(|k| {
                let i = data.columns.iter().position(|c| c.name == *k)?;
                Some(rt_service::KeyValue {
                    column: k.clone(),
                    ty: schema.column(k)?.ty.clone(),
                    value: values.get(i)?.clone(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let texts = data
            .columns
            .iter()
            .zip(values)
            .filter_map(|(c, v)| match v {
                Value::Text(t) => Some((c.name.clone(), t.to_string())),
                _ => None,
            })
            .collect();
        Some(Row {
            tab: key,
            key: row,
            values: texts,
            table,
            handle,
            database,
        })
    }

    /// A "Referenced by" line clicked: its table's rows whose key holds
    /// the active row's values.
    pub(super) fn follow_reference(
        &mut self,
        a: &FollowReference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(r) = &self.referenced else { return };
        let Some((link, _)) = r.lines.get(a.line) else {
            return;
        };
        let values = link
            .columns
            .iter()
            .zip(&link.referenced)
            .map(|(child, parent)| {
                let (_, v) = r.values.iter().find(|(c, _)| c == parent)?;
                Some((child.clone(), v.clone()))
            })
            .collect::<Option<Vec<_>>>();
        let (Some(values), child) = (values, link.child.clone()) else {
            return;
        };
        self.open_followed(&child, values, window, cx);
    }
}
