//! SQL completion: the
//! editor's completion list, fed by `rt_sql::complete` over the connection's
//! catalog (`rt_service::shell::complete` on a document connection). A table's columns are read (through the schema cache) the first
//! time it is in scope, and the list waits for them.

use std::sync::Arc;

use gpui_kit::component::input::{CompletionProvider, Rope, RopeExt};
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, Range, TextEdit,
};
use rt_core::{CatalogData, CatalogRequest, ConnectionId, TableRef};
use rt_service::ConnectionHandle;
use rt_sql::Dialect;
use rt_sql::complete::{Completion, SchemaIndex, Suggestion, SuggestionKind, complete};

use crate::backend::{Backend, catalog};
use crate::views::workspace::WorkspaceWindow;

/// What completion needs of a connection, read from the workspace.
pub(crate) struct Source {
    /// `None`: a document connection, its statements the shell's
    /// (`rt_service::shell::complete`).
    pub dialect: Option<Dialect>,
    pub index: Arc<SchemaIndex>,
    pub handle: ConnectionHandle,
    /// The database listed: the one columns are read in.
    pub database: Option<String>,
}

/// The provider of one SQL tab's editor.
pub struct SqlCompletions {
    pub(crate) view: WeakEntity<WorkspaceWindow>,
    pub(crate) connection: ConnectionId,
}

impl CompletionProvider for SqlCompletions {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        let (view, id, rope) = (self.view.clone(), self.connection, text.clone());
        cx.spawn(async move |cx| {
            let sql = Arc::new(rope.to_string());
            // At most one round of reading columns: a table that can't be
            // read is stored without columns, so the second pass is final.
            let mut read = false;
            loop {
                let Some(source) = view.update(cx, |v, _| v.completion_source(id))? else {
                    return Ok(CompletionResponse::Array(Vec::new()));
                };
                let found = {
                    let (sql, index, d) = (sql.clone(), source.index.clone(), source.dialect);
                    cx.background_spawn(async move {
                        match d {
                            Some(d) => complete(&d, &sql, offset, &index),
                            None => rt_service::shell::complete(&sql, offset, &index),
                        }
                    })
                    .await
                };
                if found.missing.is_empty() || read {
                    return Ok(CompletionResponse::Array(items(&rope, &found)));
                }
                read = true;
                for table in found.missing {
                    let request = CatalogRequest::Table(TableRef {
                        database: source.database.clone(),
                        ..table.clone()
                    });
                    let events = cx.update(|cx| {
                        cx.try_global::<Backend>()
                            .map(|b| b.load(source.handle, request))
                    });
                    let columns = match events {
                        Some(events) => match catalog(&events).await {
                            Ok(CatalogData::Table(s)) => {
                                s.columns.iter().map(|c| c.name.clone()).collect()
                            }
                            _ => Vec::new(),
                        },
                        None => Vec::new(),
                    };
                    view.update(cx, |v, _| v.set_completion_columns(id, &table, columns))?;
                }
            }
        })
    }

    /// Typing a name, or a `.` after one.
    fn is_completion_trigger(&self, _offset: usize, new_text: &str, cx: &mut App) -> bool {
        // Settings → Suggest names as you type; ⌃Space asks regardless.
        crate::storage::settings::current(cx).editor.suggest
            && !new_text.is_empty()
            && new_text
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
    }
}

/// The list's rows: each replaces the word typed (`Completion::replace`).
pub fn items(rope: &Rope, c: &Completion) -> Vec<CompletionItem> {
    let range = Range::new(
        rope.offset_to_position(c.replace.start),
        rope.offset_to_position(c.replace.end),
    );
    c.items
        .iter()
        .map(|s| CompletionItem {
            label: s.label.clone(),
            detail: Some(detail(s)),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(
                range,
                s.insert.clone(),
            ))),
            ..CompletionItem::default()
        })
        .collect()
}

/// The kind, after a column's table or a table's schema: "users · column".
fn detail(s: &Suggestion) -> String {
    let kind = match s.kind {
        SuggestionKind::Column => "column",
        SuggestionKind::Table => "table",
        SuggestionKind::View => "view",
        SuggestionKind::Schema => "schema",
        SuggestionKind::Function => "function",
        SuggestionKind::Keyword => "keyword",
    };
    match &s.detail {
        Some(d) => format!("{d} · {kind}"),
        None => kind.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::input::{Rope, RopeExt};
    use lsp_types::CompletionTextEdit;
    use rt_sql::complete::{Completion, Suggestion, SuggestionKind};

    use super::items;

    fn suggestion(kind: SuggestionKind, label: &str, detail: Option<&str>) -> Suggestion {
        Suggestion {
            kind,
            label: label.into(),
            insert: format!("\"{label}\""),
            detail: detail.map(str::to_string),
        }
    }

    #[test]
    fn items_replace_the_word_typed_and_name_the_kind() {
        let rope = Rope::from("SELECT u.na\nFROM users u");
        let c = Completion {
            replace: 9..11,
            items: vec![
                suggestion(SuggestionKind::Column, "name", Some("u")),
                suggestion(SuggestionKind::Keyword, "NOT", None),
            ],
            missing: Vec::new(),
        };
        let items = items(&rope, &c);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].label, "name");
        assert_eq!(items[0].detail.as_deref(), Some("u · column"));
        assert_eq!(items[1].detail.as_deref(), Some("keyword"));
        let Some(CompletionTextEdit::Edit(edit)) = &items[0].text_edit else {
            panic!("no edit: {:?}", items[0]);
        };
        assert_eq!(edit.new_text, "\"name\"");
        assert_eq!(rope.position_to_offset(&edit.range.start), 9);
        assert_eq!(rope.position_to_offset(&edit.range.end), 11);
    }
}
