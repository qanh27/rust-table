//! A function's or procedure's tab: its definition, highlighted, with
//! Copy and Open in SQL.

use super::*;
use rt_core::ObjectRef;

/// A function tab's definition: reading (`None`), or read.
pub(super) struct FunctionText {
    text: Option<Result<Option<String>, DbError>>,
    view: Option<Entity<EditorState>>,
}

impl WorkspaceWindow {
    /// The current tab's function, as the catalog names it.
    fn function_ref(&self) -> Option<(ConnectionId, ObjectRef)> {
        let c = self.ws.current()?;
        let t = c.current_tab().filter(|t| t.kind == ObjectKind::Function)?;
        let database = c.listed_database()?;
        let o = c.catalog.objects().iter().find(|o| {
            matches!(
                o.kind,
                rt_core::ObjectKind::Function | rt_core::ObjectKind::Procedure
            ) && o.schema == t.schema
                && o.name == t.name
        })?;
        Some((
            c.cfg.id,
            crate::model::overview::objects::reference(o, &database),
        ))
    }

    /// A function tab shown: its definition read once, then highlighted.
    pub(super) fn ensure_function(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.function_ref() else {
            return;
        };
        match self.functions.get_mut(&key) {
            Some(f) => {
                if f.view.is_none()
                    && let Some(Ok(Some(text))) = &f.text
                {
                    let text = text.clone();
                    f.view = Some(sql_editor::state(&text, None, window, cx));
                }
                return;
            }
            None => {
                self.functions.insert(
                    key.clone(),
                    FunctionText {
                        text: None,
                        view: None,
                    },
                );
            }
        }
        let (Some(handle), Some(b)) = (
            self.ws.current().and_then(|c| c.handle()),
            cx.try_global::<Backend>(),
        ) else {
            return;
        };
        let events = b.load(handle, CatalogRequest::Definition(key.1.clone()));
        cx.spawn(async move |this, cx| {
            let text = match catalog(&events).await {
                Ok(CatalogData::Definition(t)) => Ok(t),
                Ok(_) => Err(DbError::ConnectionLost),
                Err(e) => Err(e),
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(f) = this.functions.get_mut(&key) {
                    f.text = Some(text);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The function's definition (tests): `None` while it reads.
    pub fn function_definition(&self) -> Option<Result<Option<String>, DbError>> {
        let key = self.function_ref()?;
        self.functions.get(&key)?.text.clone()
    }

    /// The function tab's body.
    pub(super) fn function_body(&self, p: &Palette) -> AnyElement {
        let name = self
            .ws
            .current()
            .and_then(|c| c.current_tab())
            .map(|t| t.name.clone())
            .unwrap_or_default();
        let f = self.function_ref().and_then(|k| self.functions.get(&k));
        let body: AnyElement = match f.and_then(|f| f.text.as_ref()) {
            None => div()
                .p(px(metrics::SPACE[5]))
                .text_color(color(p.muted))
                .child("Reading the definition…")
                .into_any_element(),
            Some(Err(e)) => {
                let (title, hint) = match connect_result::failed(e) {
                    connect_result::Note::Failed { title, hint, .. } => (title, hint),
                    connect_result::Note::Ok(t) => (t, String::new()),
                };
                error_banner(title, hint, p).into_any_element()
            }
            Some(Ok(None)) => div()
                .flex_1()
                .flex()
                .items_center()
                .child(empty_state(
                    format!("{name} has no definition to show"),
                    "It is built in, or this login can't read it.",
                    p,
                ))
                .into_any_element(),
            Some(Ok(Some(_))) => div()
                .flex_1()
                .min_h_0()
                .children(f.and_then(|f| f.view.clone()).map(|e| {
                    sql_editor::read_only(&e, type_scale::CODE_DDL as u8).into_any_element()
                }))
                .into_any_element(),
        };
        let has_text = matches!(f.and_then(|f| f.text.as_ref()), Some(Ok(Some(_))));
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(color(p.panel))
            .child(
                div()
                    .flex_none()
                    .h(px(metrics::TOOLBAR))
                    .px(px(metrics::SPACE[4]))
                    .flex()
                    .items_center()
                    .gap(px(metrics::SPACE[2]))
                    .border_b_1()
                    .border_color(color(p.hair))
                    .bg(color(p.ground))
                    .child(div().flex_1())
                    .when(has_text, |d| {
                        d.child(button(
                            "copy-function",
                            "Copy All",
                            Some(IconName::Copy),
                            ButtonKind::Ghost,
                            Box::new(CopyDefinition),
                            p,
                        ))
                        .child(button(
                            "function-sql",
                            "Open in SQL",
                            Some(IconName::FileCode),
                            ButtonKind::Ghost,
                            Box::new(OpenDefinitionInSql),
                            p,
                        ))
                    }),
            )
            .child(body)
            .into_any_element()
    }

    /// The function tab's definition text, when read.
    pub(super) fn function_text(&self) -> Option<String> {
        let key = self.function_ref()?;
        self.functions
            .get(&key)?
            .text
            .as_ref()?
            .as_ref()
            .ok()?
            .clone()
    }
}
