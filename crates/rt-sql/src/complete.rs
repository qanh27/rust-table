//! Autocomplete: what fits at the cursor in SQL being typed, from
//! the tokens alone (incomplete SQL never parses). Pure: the schema comes in
//! as a `SchemaIndex` the app builds from its schema cache.
//!
//! The cursor's statement runs from the `;` before it to the `;` after it.
//! Where the cursor stands decides what is offered:
//! - at the start: statement keywords;
//! - after `FROM`, `JOIN`, `INTO`, `UPDATE`, `TABLE`, `TRUNCATE`,
//!   `DESCRIBE` (or a `,` in a `FROM` list): tables, views, schemas;
//! - after `name.`: that alias's or table's columns, or that schema's tables;
//! - in an `INSERT INTO t (…)` column list: `t`'s columns;
//! - where an expression starts (after `SELECT`, `WHERE`, `ON`, `AND`, `BY`,
//!   `SET`, `,`, `(`, an operator): the columns of the tables in scope, then
//!   functions, then keywords;
//! - after a value: keywords;
//! - in a string, comment, number or parameter: nothing.
//!
//! Tables in scope are those named after `FROM`, `JOIN` or `UPDATE`
//! anywhere in the statement (an `INTO` table only feeds its column list), at the cursor's parenthesis level or one
//! enclosing it, with their aliases.

use std::collections::HashSet;
use std::ops::Range;

use rt_core::TableRef;

use crate::dialect::Dialect;
use crate::quote::quote_ident;
use crate::tokens::{Token, TokenKind, tokenize};

/// What the completer knows about the database.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SchemaIndex {
    pub schemas: Vec<String>,
    /// Tables outside it are inserted with their schema.
    pub default_schema: Option<String>,
    pub tables: Vec<IndexTable>,
    /// User functions; the built-in ones are added.
    pub functions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexTable {
    pub schema: Option<String>,
    pub name: String,
    pub view: bool,
    /// `None`: not loaded yet (see `Completion::missing`).
    pub columns: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SuggestionKind {
    Column,
    Table,
    View,
    Schema,
    Function,
    Keyword,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Suggestion {
    pub kind: SuggestionKind,
    /// As listed.
    pub label: String,
    /// As typed into the editor: quoted where the name needs it.
    pub insert: String,
    /// The column's table (alias), or the table's schema.
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Completion {
    /// The text an accepted suggestion replaces: the word at the cursor.
    pub replace: Range<usize>,
    /// Matching what is typed so far, best first.
    pub items: Vec<Suggestion>,
    /// Tables in scope whose columns aren't in the index: load them and ask
    /// again.
    pub missing: Vec<TableRef>,
}

/// What fits at byte offset `cursor` of `sql`.
pub fn complete(d: &Dialect, sql: &str, cursor: usize, index: &SchemaIndex) -> Completion {
    let mut cursor = cursor.min(sql.len());
    while !sql.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let tokens = tokenize(d, sql);
    let mut replace = cursor..cursor;
    let mut typed = String::new();
    let mut quoted = false;
    // Tokens wholly before the word being typed.
    let mut before = tokens.iter().take_while(|t| t.end <= cursor).count();
    if let Some((i, t)) = tokens
        .iter()
        .enumerate()
        .find(|(_, t)| t.start < cursor && cursor <= t.end)
    {
        match t.kind {
            TokenKind::Word => {
                replace = t.start..t.end;
                typed = sql[t.start..cursor].to_string();
                before = i;
            }
            TokenKind::QuotedIdent if cursor < t.end || !closed(t.text(sql)) => {
                replace = t.start..t.end;
                typed = crate::quote::unquote_ident(&sql[t.start..cursor]);
                quoted = true;
                before = i;
            }
            TokenKind::LineComment | TokenKind::Number | TokenKind::Parameter => {
                return Completion {
                    replace,
                    ..Completion::default()
                };
            }
            TokenKind::String | TokenKind::BlockComment | TokenKind::ExecutableComment
                if cursor < t.end || !closed(t.text(sql)) =>
            {
                return Completion {
                    replace,
                    ..Completion::default()
                };
            }
            _ => {}
        }
    }
    let is_semi = |t: &Token| t.kind == TokenKind::Punct && t.text(sql) == ";";
    let start = tokens[..before]
        .iter()
        .rposition(is_semi)
        .map_or(0, |i| i + 1);
    let end = tokens[before..]
        .iter()
        .position(is_semi)
        .map_or(tokens.len(), |i| before + i);
    let st = Statement::new(sql, &tokens[start..end], before - start);
    let spot = st.spot();
    let in_scope = st.refs_in_scope();
    let mut c = Collect {
        d,
        index,
        typed: &typed,
        quoted,
        items: Vec::new(),
        missing: Vec::new(),
    };
    match spot {
        Spot::Start => c.keywords(STARTERS),
        Spot::Tables => {
            c.tables(None);
            c.schemas();
        }
        Spot::Qualified(parts) => {
            let refs = st.refs(|_| true);
            match parts.as_slice() {
                [q] => {
                    let by_alias = refs
                        .iter()
                        .find(|r| r.alias.as_deref().is_some_and(|a| eq(a, q)));
                    let by_name = || refs.iter().find(|r| r.alias.is_none() && eq(r.name(), q));
                    match by_alias.or_else(by_name) {
                        Some(r) => c.columns_of(r.schema(), r.name(), None),
                        None => c.columns_of(None, q, None),
                    }
                    if index.schemas.iter().any(|s| eq(s, q)) {
                        c.tables(Some(q));
                    }
                }
                [schema, table] => c.columns_of(Some(schema), table, None),
                _ => {}
            }
        }
        Spot::InsertColumns(parts) => {
            let (schema, table) = split_parts(&parts);
            c.columns_of(schema, table, None);
        }
        Spot::Expression => {
            for r in &in_scope {
                c.columns_of(r.schema(), r.name(), Some(r.label()));
            }
            c.functions();
            c.keywords(KEYWORDS);
        }
        Spot::Keywords => c.keywords(KEYWORDS),
    }
    // The same name can be offered twice (a column of two tables in scope
    // under one label): keep the first. A set, not `contains`: a large
    // schema lists thousands of tables.
    let mut seen = HashSet::new();
    let mut items = c.items;
    items.retain(|s| seen.insert(s.clone()));
    Completion {
        replace,
        items,
        missing: c.missing,
    }
}

#[derive(Debug, PartialEq)]
enum Spot {
    Start,
    Tables,
    /// `a.` or `s.t.`: the names before the dot.
    Qualified(Vec<String>),
    InsertColumns(Vec<String>),
    Expression,
    Keywords,
}

/// A table named in the statement.
#[derive(Debug)]
struct Ref {
    /// Index into `Statement::sig` of the group it sits in.
    group: Option<usize>,
    /// `[name]` or `[schema, name]`.
    parts: Vec<String>,
    alias: Option<String>,
}

impl Ref {
    fn name(&self) -> &str {
        self.parts.last().map_or("", String::as_str)
    }

    fn schema(&self) -> Option<&str> {
        (self.parts.len() > 1).then(|| self.parts[self.parts.len() - 2].as_str())
    }

    fn label(&self) -> &str {
        self.alias.as_deref().unwrap_or(self.name())
    }
}

struct Statement<'a> {
    sql: &'a str,
    /// The statement's tokens without trivia.
    sig: Vec<Token>,
    /// For each of `sig`, the index of the innermost `(` it is in.
    group: Vec<Option<usize>>,
    /// How many of `sig` come before the cursor's word.
    before: usize,
}

impl<'a> Statement<'a> {
    fn new(sql: &'a str, tokens: &[Token], before: usize) -> Self {
        let mut sig = Vec::new();
        let mut sig_before = 0;
        for (i, t) in tokens.iter().enumerate() {
            if t.is_trivia() {
                continue;
            }
            if i < before {
                sig_before += 1;
            }
            sig.push(*t);
        }
        let mut group = Vec::with_capacity(sig.len());
        let mut open: Vec<usize> = Vec::new();
        for (i, t) in sig.iter().enumerate() {
            match t.text(sql) {
                ")" if t.kind == TokenKind::Punct => {
                    open.pop();
                    group.push(open.last().copied());
                }
                "(" if t.kind == TokenKind::Punct => {
                    group.push(open.last().copied());
                    open.push(i);
                }
                _ => group.push(open.last().copied()),
            }
        }
        Statement {
            sql,
            sig,
            group,
            before: sig_before,
        }
    }

    fn text(&self, i: usize) -> &'a str {
        self.sig[i].text(self.sql)
    }

    fn punct(&self, i: usize, p: &str) -> bool {
        self.sig.get(i).is_some_and(|t| t.kind == TokenKind::Punct) && self.text(i) == p
    }

    /// The upper-case keyword at `i`, if it is one.
    fn keyword(&self, i: usize) -> Option<String> {
        let t = self.sig.get(i)?;
        let w = t.text(self.sql).to_ascii_uppercase();
        (t.kind == TokenKind::Word && is_keyword(&w)).then_some(w)
    }

    /// The name at `i` (a plain word that isn't a keyword, or a quoted name).
    fn name(&self, i: usize) -> Option<String> {
        let t = self.sig.get(i)?;
        match t.kind {
            TokenKind::Word if self.keyword(i).is_none() => Some(t.text(self.sql).to_string()),
            TokenKind::QuotedIdent => Some(crate::quote::unquote_ident(t.text(self.sql))),
            _ => None,
        }
    }

    /// `a`, `a.b`: the names ending at `i` (inclusive), first to last.
    fn dotted_back(&self, i: usize) -> Vec<String> {
        let mut parts = Vec::new();
        let mut j = i;
        while let Some(n) = self.name(j) {
            parts.push(n);
            if j >= 2 && self.punct(j - 1, ".") {
                j -= 2;
            } else {
                break;
            }
        }
        parts.reverse();
        parts
    }

    /// The groups enclosing the cursor, innermost first, then the top level.
    fn cursor_groups(&self) -> Vec<Option<usize>> {
        let mut open: Vec<usize> = Vec::new();
        for i in 0..self.before {
            if self.punct(i, "(") {
                open.push(i);
            } else if self.punct(i, ")") {
                open.pop();
            }
        }
        let mut out: Vec<Option<usize>> = open.into_iter().rev().map(Some).collect();
        out.push(None);
        out
    }

    fn spot(&self) -> Spot {
        let n = self.before;
        if n == 0 {
            return Spot::Start;
        }
        let last = n - 1;
        if self.punct(last, ".") {
            return match last.checked_sub(1) {
                Some(q) => Spot::Qualified(self.dotted_back(q)),
                None => Spot::Keywords,
            };
        }
        if let Some(k) = self.keyword(last) {
            return match k.as_str() {
                k if TABLE_WORDS.contains(&k) => Spot::Tables,
                k if EXPRESSION_WORDS.contains(&k) => Spot::Expression,
                _ => Spot::Keywords,
            };
        }
        let t = self.sig[last];
        if t.kind == TokenKind::Punct {
            return match self.text(last) {
                "," => match self.clause(last) {
                    Some(k) if k == "FROM" => Spot::Tables,
                    Some(k) if k == "(" => self.paren_spot(last),
                    _ => Spot::Expression,
                },
                "(" => self.paren_spot(last + 1),
                ")" => Spot::Keywords,
                _ => Spot::Expression,
            };
        }
        Spot::Keywords
    }

    /// Inside the parentheses whose contents start before `i`: an `INSERT`
    /// column list, a subquery, or an expression.
    fn paren_spot(&self, i: usize) -> Spot {
        let mut depth = 0usize;
        let mut j = i;
        while j > 0 {
            j -= 1;
            if self.punct(j, ")") {
                depth += 1;
            } else if self.punct(j, "(") {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
        }
        if !self.punct(j, "(") || j == 0 {
            return Spot::Expression;
        }
        let parts = self.dotted_back(j - 1);
        let named_at = j - 1 - 2 * (parts.len().saturating_sub(1));
        if !parts.is_empty()
            && named_at > 0
            && self.keyword(named_at - 1).as_deref() == Some("INTO")
        {
            return Spot::InsertColumns(parts);
        }
        match self.keyword(j - 1).as_deref() {
            Some("FROM" | "JOIN" | "EXISTS") => Spot::Start,
            _ => Spot::Expression,
        }
    }

    /// The clause keyword (or `(`) a token at `i` belongs to, walking back
    /// at its own parenthesis level.
    fn clause(&self, i: usize) -> Option<String> {
        let mut depth = 0usize;
        let mut j = i;
        while j > 0 {
            j -= 1;
            if self.punct(j, ")") {
                depth += 1;
            } else if self.punct(j, "(") {
                if depth == 0 {
                    return Some("(".into());
                }
                depth -= 1;
            } else if depth == 0
                && let Some(k) = self.keyword(j)
                && CLAUSES.contains(&k.as_str())
            {
                return Some(k);
            }
        }
        None
    }

    /// Every table named after `FROM`, `JOIN` or `UPDATE` whose
    /// group passes `keep`.
    fn refs(&self, keep: impl Fn(Option<usize>) -> bool) -> Vec<Ref> {
        let mut out = Vec::new();
        for i in 0..self.sig.len() {
            let Some(k) = self.keyword(i) else { continue };
            if !matches!(k.as_str(), "FROM" | "JOIN" | "UPDATE") {
                continue;
            }
            let mut j = i + 1;
            while let Some(first) = self.name(j) {
                let mut parts = vec![first];
                let mut k2 = j + 1;
                while self.punct(k2, ".")
                    && let Some(n) = self.name(k2 + 1)
                {
                    parts.push(n);
                    k2 += 2;
                }
                // A function in FROM (`generate_series(…)`), not a table.
                if self.punct(k2, "(") {
                    break;
                }
                let mut alias = None;
                if self.keyword(k2).as_deref() == Some("AS") {
                    alias = self.name(k2 + 1);
                    k2 += 2;
                } else if let Some(a) = self.name(k2) {
                    alias = Some(a);
                    k2 += 1;
                }
                if keep(self.group[j]) {
                    out.push(Ref {
                        group: self.group[j],
                        parts,
                        alias,
                    });
                }
                if k == "FROM" && self.punct(k2, ",") {
                    j = k2 + 1;
                } else {
                    break;
                }
            }
        }
        out
    }

    fn refs_in_scope(&self) -> Vec<Ref> {
        let groups = self.cursor_groups();
        let mut refs = self.refs(|g| groups.contains(&g));
        // Innermost first.
        refs.sort_by_key(|r| groups.iter().position(|g| *g == r.group));
        refs
    }
}

struct Collect<'a> {
    d: &'a Dialect,
    index: &'a SchemaIndex,
    typed: &'a str,
    quoted: bool,
    items: Vec<Suggestion>,
    missing: Vec<TableRef>,
}

impl Collect<'_> {
    fn push(&mut self, kind: SuggestionKind, label: &str, insert: String, detail: Option<String>) {
        if !starts_with(label, self.typed) {
            return;
        }
        self.items.push(Suggestion {
            kind,
            label: label.to_string(),
            insert,
            detail,
        });
    }

    fn ident(&self, name: &str) -> String {
        if !self.quoted && bare(name) {
            name.to_string()
        } else {
            quote_ident(self.d, name)
        }
    }

    fn keywords(&mut self, list: &[&str]) {
        if self.quoted {
            return;
        }
        let lower = !self.typed.is_empty() && !self.typed.chars().any(|c| c.is_ascii_uppercase());
        for k in list {
            let insert = if lower {
                k.to_ascii_lowercase()
            } else {
                k.to_string()
            };
            self.push(SuggestionKind::Keyword, k, insert, None);
        }
    }

    fn schemas(&mut self) {
        for s in &self.index.schemas {
            let insert = self.ident(s);
            self.push(SuggestionKind::Schema, s, insert, None);
        }
    }

    /// Tables and views: all, or those in `schema` (inserted bare).
    fn tables(&mut self, schema: Option<&str>) {
        for t in &self.index.tables {
            // Before building its insert text: most tables don't match.
            if !starts_with(&t.name, self.typed) {
                continue;
            }
            if let Some(s) = schema
                && !t.schema.as_deref().is_some_and(|ts| eq(ts, s))
            {
                continue;
            }
            let qualify = schema.is_none()
                && t.schema.is_some()
                && !t
                    .schema
                    .as_deref()
                    .zip(self.index.default_schema.as_deref())
                    .is_some_and(|(a, b)| eq(a, b));
            let insert = match (&t.schema, qualify) {
                (Some(s), true) => format!("{}.{}", self.ident(s), self.ident(&t.name)),
                _ => self.ident(&t.name),
            };
            let kind = if t.view {
                SuggestionKind::View
            } else {
                SuggestionKind::Table
            };
            self.push(kind, &t.name, insert, t.schema.clone());
        }
    }

    /// The columns of `schema.table` (or `table` in any schema, the default
    /// first); unloaded ones go to `missing`.
    fn columns_of(&mut self, schema: Option<&str>, table: &str, detail: Option<&str>) {
        let index = self.index;
        let found = index
            .tables
            .iter()
            .filter(|t| eq(&t.name, table))
            .filter(|t| match schema {
                Some(s) => t.schema.as_deref().is_some_and(|ts| eq(ts, s)),
                None => true,
            })
            .min_by_key(|t| {
                t.schema
                    .as_deref()
                    .zip(index.default_schema.as_deref())
                    .map_or(1, |(a, b)| usize::from(!eq(a, b)))
            });
        let Some(t) = found else { return };
        let Some(columns) = &t.columns else {
            let r = TableRef {
                database: None,
                schema: t.schema.clone(),
                name: t.name.clone(),
            };
            if !self.missing.contains(&r) {
                self.missing.push(r);
            }
            return;
        };
        let detail = detail.unwrap_or(&t.name).to_string();
        for col in columns {
            let insert = self.ident(col);
            self.push(SuggestionKind::Column, col, insert, Some(detail.clone()));
        }
    }

    fn functions(&mut self) {
        if self.quoted {
            return;
        }
        let index = self.index;
        for f in &index.functions {
            let insert = self.ident(f);
            self.push(SuggestionKind::Function, f, insert, None);
        }
        for f in crate::classify::BUILTIN_FUNCTIONS {
            self.push(SuggestionKind::Function, f, f.to_string(), None);
        }
    }
}

fn split_parts(parts: &[String]) -> (Option<&str>, &str) {
    match parts {
        [.., s, t] => (Some(s.as_str()), t.as_str()),
        [t] => (None, t.as_str()),
        [] => (None, ""),
    }
}

fn eq(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn starts_with(label: &str, typed: &str) -> bool {
    label.to_lowercase().starts_with(&typed.to_lowercase())
}

/// A string, comment or quoted name that has its closing mark.
fn closed(text: &str) -> bool {
    if text.starts_with("/*") {
        return text.len() >= 4 && text.ends_with("*/");
    }
    // Postgres `E'…'`: the quote after the E.
    let body = text.strip_prefix(['E', 'e']).unwrap_or(text);
    match body.chars().next() {
        Some('$') => match body[1..].find('$') {
            Some(i) => {
                let tag = &body[..i + 2];
                body.len() >= 2 * tag.len() && body.ends_with(tag)
            }
            None => false,
        },
        Some(open) => {
            let close = if open == '[' { ']' } else { open };
            body.chars().count() >= 2 && body.ends_with(close)
        }
        None => false,
    }
}

/// Needs no quotes on any engine: lower case, digits, `_`, not a keyword.
fn bare(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !is_keyword(&name.to_ascii_uppercase())
}

fn is_keyword(upper: &str) -> bool {
    KEYWORDS.binary_search(&upper).is_ok()
}

/// After these, a table name.
const TABLE_WORDS: &[&str] = &[
    "DESCRIBE", "FROM", "INTO", "JOIN", "TABLE", "TRUNCATE", "UPDATE",
];

/// After these, an expression.
const EXPRESSION_WORDS: &[&str] = &[
    "AND",
    "BETWEEN",
    "BY",
    "CASE",
    "DISTINCT",
    "ELSE",
    "HAVING",
    "IN",
    "IS",
    "LIKE",
    "NOT",
    "ON",
    "OR",
    "RETURNING",
    "SELECT",
    "SET",
    "THEN",
    "USING",
    "VALUES",
    "WHEN",
    "WHERE",
];

/// What a `,` can continue.
const CLAUSES: &[&str] = &[
    "BY",
    "FROM",
    "INTO",
    "RETURNING",
    "SELECT",
    "SET",
    "USING",
    "VALUES",
    "WHERE",
];

/// Where a statement starts.
const STARTERS: &[&str] = &[
    "ALTER", "BEGIN", "COMMIT", "CREATE", "DELETE", "DESCRIBE", "DROP", "EXPLAIN", "INSERT",
    "ROLLBACK", "SELECT", "SHOW", "TRUNCATE", "UPDATE", "VALUES", "WITH",
];

/// Sorted: `is_keyword` searches it.
const KEYWORDS: &[&str] = &[
    "ADD",
    "ALL",
    "ALTER",
    "AND",
    "ANY",
    "AS",
    "ASC",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASE",
    "CAST",
    "COLUMN",
    "COMMIT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "DATABASE",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DESCRIBE",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FETCH",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "GROUP",
    "HAVING",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTO",
    "IS",
    "JOIN",
    "KEY",
    "LEFT",
    "LIKE",
    "LIMIT",
    "NATURAL",
    "NOT",
    "NULL",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OUTER",
    "PRIMARY",
    "REFERENCES",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "SCHEMA",
    "SELECT",
    "SET",
    "SHOW",
    "TABLE",
    "THEN",
    "TRUE",
    "TRUNCATE",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VALUES",
    "VIEW",
    "WHEN",
    "WHERE",
    "WITH",
];

#[cfg(test)]
mod tests {
    use rt_core::{Product, ServerInfo, Version};

    use super::*;

    const PG: &[Product] = &[Product::Postgres];
    const MY: &[Product] = &[Product::MySql, Product::MariaDb];
    const LITE: &[Product] = &[Product::Sqlite];
    const ALL: &[Product] = &[
        Product::Postgres,
        Product::MySql,
        Product::MariaDb,
        Product::Sqlite,
    ];

    fn d(product: Product) -> Dialect {
        Dialect::for_server(&ServerInfo {
            product,
            version: Version::new(16, 0, 0),
        })
        .unwrap()
    }

    fn table(schema: &str, name: &str, columns: Option<&[&str]>) -> IndexTable {
        IndexTable {
            schema: Some(schema.into()),
            name: name.into(),
            view: false,
            columns: columns.map(|c| c.iter().map(|s| s.to_string()).collect()),
        }
    }

    /// One keystroke's completion, filtering included, stays under a
    /// frame (16 ms) on a large schema: 10,000 tables in 20 schemas, 30
    /// columns each, in a 4,000-line script, the caret in its middle. The
    /// frame is checked in release builds, as shipped (`cargo test -p rt-sql
    /// --release --lib a_keystroke`); unoptimised, the bound is 100 ms, which
    /// still fails anything quadratic in the schema's size.
    #[test]
    fn a_keystroke_completes_within_a_frame_on_a_large_schema() {
        let columns: Vec<String> = (0..30).map(|c| format!("column_{c}")).collect();
        let big = SchemaIndex {
            schemas: (0..20).map(|s| format!("schema_{s}")).collect(),
            default_schema: Some("schema_0".into()),
            tables: (0..10_000)
                .map(|t| IndexTable {
                    schema: Some(format!("schema_{}", t % 20)),
                    name: format!("table_{t}"),
                    view: false,
                    columns: Some(columns.clone()),
                })
                .collect(),
            functions: (0..500).map(|f| format!("function_{f}")).collect(),
        };
        let filler = "SELECT id, name FROM table_1 WHERE id = 1;\n".repeat(2_000);
        for (what, statement) in [
            ("tables", "SELECT * FROM table_12"),
            ("columns", "SELECT t.col FROM table_12 t"),
            ("select list", "SELECT col FROM table_12, table_13"),
            ("keywords", "SEL"),
            ("every table", "SELECT * FROM "),
        ] {
            let sql = format!("{filler}{statement};\n{filler}");
            let caret = filler.len()
                + match what {
                    "columns" => "SELECT t.col".len(),
                    "select list" => "SELECT col".len(),
                    _ => statement.len(),
                };
            let d = d(Product::Postgres);
            let started = std::time::Instant::now();
            let runs = 5;
            let mut found = 0;
            for _ in 0..runs {
                found = complete(&d, &sql, caret, &big).items.len();
            }
            let each = started.elapsed() / runs;
            println!("{what}: {found} items in {each:?}");
            assert!(found > 0, "{what}");
            let frame = if cfg!(debug_assertions) { 100 } else { 16 };
            assert!(
                each < std::time::Duration::from_millis(frame),
                "{what}: {each:?}"
            );
        }
    }

    fn index() -> SchemaIndex {
        SchemaIndex {
            schemas: vec!["public".into(), "sales".into()],
            default_schema: Some("public".into()),
            tables: vec![
                table("public", "users", Some(&["id", "name", "email"])),
                table("public", "orders", Some(&["id", "user_id", "total"])),
                table("sales", "invoices", Some(&["id", "Amount Due"])),
                IndexTable {
                    view: true,
                    ..table("public", "active_users", None)
                },
                table("public", "Mixed", Some(&["Col"])),
            ],
            functions: vec!["my_fn".into()],
        }
    }

    /// `sql` with `|` at the cursor.
    /// A table twice in scope under one name: its columns once each.
    #[test]
    fn a_name_in_scope_twice_offers_its_columns_once() {
        let c = at(Product::Postgres, "SELECT na| FROM users, users");
        let names: Vec<&str> = c
            .items
            .iter()
            .filter(|s| s.kind == SuggestionKind::Column)
            .map(|s| s.label.as_str())
            .collect();
        assert_eq!(names, ["name"], "{:?}", c.items);
    }

    fn at(product: Product, sql: &str) -> Completion {
        let cursor = sql.find('|').unwrap();
        let sql = sql.replacen('|', "", 1);
        complete(&d(product), &sql, cursor, &index())
    }

    fn tag(s: &Suggestion) -> String {
        let k = match s.kind {
            SuggestionKind::Column => 'c',
            SuggestionKind::Table => 't',
            SuggestionKind::View => 'v',
            SuggestionKind::Schema => 's',
            SuggestionKind::Function => 'f',
            SuggestionKind::Keyword => 'k',
        };
        format!("{k}:{}", s.label)
    }

    /// (products, SQL with `|` at the cursor, the kinds offered (`c`olumn,
    /// `t`able, `v`iew, `s`chema, `f`unction, `k`eyword), offered, not
    /// offered).
    #[allow(clippy::type_complexity)]
    const CASES: &[(&[Product], &str, &str, &[&str], &[&str])] = &[
        // Statement start.
        (
            ALL,
            "|",
            "k",
            &["k:SELECT", "k:WITH", "k:INSERT"],
            &["k:WHERE"],
        ),
        (ALL, "sel|", "k", &["k:SELECT"], &["k:DELETE"]),
        (ALL, "SELECT 1; |", "k", &["k:SELECT"], &["k:WHERE"]),
        // Tables.
        (
            ALL,
            "SELECT * FROM |",
            "tvs",
            &[
                "t:users",
                "t:orders",
                "t:invoices",
                "v:active_users",
                "s:public",
                "s:sales",
            ],
            &[],
        ),
        (ALL, "SELECT * FROM us|", "t", &["t:users"], &["t:orders"]),
        (
            ALL,
            "SELECT * FROM users u JOIN |",
            "tvs",
            &["t:orders"],
            &[],
        ),
        (
            ALL,
            "SELECT * FROM users LEFT JOIN or|",
            "t",
            &["t:orders"],
            &["t:users"],
        ),
        (ALL, "SELECT * FROM users u, |", "tvs", &["t:orders"], &[]),
        (ALL, "INSERT INTO |", "tvs", &["t:users"], &[]),
        (ALL, "UPDATE |", "tvs", &["t:orders"], &[]),
        (ALL, "DELETE FROM |", "tvs", &["t:orders"], &[]),
        (ALL, "TRUNCATE |", "tvs", &["t:orders"], &[]),
        (ALL, "SELECT 1; SELECT * FROM |", "tvs", &["t:users"], &[]),
        (
            ALL,
            "SELECT * FROM sales.|",
            "tv",
            &["t:invoices"],
            &["t:users"],
        ),
        (ALL, "SELECT sales.| FROM users", "tv", &["t:invoices"], &[]),
        // `alias.`
        (
            ALL,
            "SELECT u.| FROM users u",
            "c",
            &["c:id", "c:name", "c:email"],
            &["c:total"],
        ),
        (
            ALL,
            "SELECT u.na| FROM users u",
            "c",
            &["c:name"],
            &["c:id"],
        ),
        (
            ALL,
            "SELECT o.| FROM users u JOIN orders o ON o.user_id = u.id",
            "c",
            &["c:total", "c:user_id"],
            &["c:email"],
        ),
        (ALL, "SELECT users.| FROM users", "c", &["c:email"], &[]),
        (
            ALL,
            "SELECT i.| FROM sales.invoices AS i",
            "c",
            &["c:id", "c:Amount Due"],
            &[],
        ),
        (
            ALL,
            "SELECT sales.invoices.| FROM sales.invoices",
            "c",
            &["c:Amount Due"],
            &[],
        ),
        (
            ALL,
            "SELECT * FROM users u WHERE u.id = 1 AND u.|",
            "c",
            &["c:name"],
            &[],
        ),
        (ALL, "SELECT orders.| FROM users", "c", &["c:total"], &[]),
        (ALL, "SELECT x.| FROM users u", "", &[], &[]),
        // Expressions: columns in scope, functions, keywords.
        (
            ALL,
            "SELECT | FROM users",
            "cfk",
            &[
                "c:id",
                "c:email",
                "f:count",
                "f:my_fn",
                "k:CASE",
                "k:DISTINCT",
            ],
            &["c:total"],
        ),
        (
            ALL,
            "SELECT | FROM users u JOIN orders o ON o.user_id = u.id",
            "cfk",
            &["c:email", "c:total", "c:user_id"],
            &[],
        ),
        (
            ALL,
            "SELECT name, | FROM users",
            "cfk",
            &["c:email"],
            &["c:total"],
        ),
        (
            ALL,
            "SELECT DISTINCT | FROM orders",
            "cfk",
            &["c:total"],
            &[],
        ),
        (ALL, "SELECT count(|) FROM users", "cfk", &["c:id"], &[]),
        (ALL, "SELECT id FROM users WHERE |", "cfk", &["c:name"], &[]),
        (
            ALL,
            "SELECT id FROM users WHERE name = |",
            "cfk",
            &["c:email"],
            &[],
        ),
        (
            ALL,
            "SELECT id FROM users WHERE name = 'x' AND |",
            "cfk",
            &["c:email"],
            &[],
        ),
        (
            ALL,
            "select * from users where na|",
            "ck",
            &["c:name"],
            &["c:email"],
        ),
        (
            ALL,
            "SELECT id FROM users ORDER BY |",
            "cfk",
            &["c:name"],
            &[],
        ),
        (
            ALL,
            "SELECT id FROM users GROUP BY id HAVING co|",
            "cfk",
            &["f:count"],
            &[],
        ),
        (
            ALL,
            "SELECT * FROM users LEFT JOIN orders ON |",
            "cfk",
            &["c:total", "c:email"],
            &[],
        ),
        (
            ALL,
            "SELECT CASE WHEN | FROM orders",
            "cfk",
            &["c:total"],
            &[],
        ),
        (
            ALL,
            "UPDATE orders SET |",
            "cfk",
            &["c:total"],
            &["c:email"],
        ),
        (
            ALL,
            "UPDATE orders SET total = 1 WHERE |",
            "cfk",
            &["c:user_id"],
            &[],
        ),
        (
            ALL,
            "DELETE FROM orders WHERE |",
            "cfk",
            &["c:total"],
            &["c:email"],
        ),
        (
            ALL,
            "SELECT * FROM orders; SELECT | FROM users",
            "cfk",
            &["c:email"],
            &["c:total"],
        ),
        (
            ALL,
            "SELECT * FROM users WHERE |; SELECT * FROM orders",
            "cfk",
            &["c:email"],
            &["c:total"],
        ),
        (ALL, "SELECT /* x */ |", "fk", &["f:count"], &[]),
        // Nesting: a subquery sees its own tables and the outer ones; the
        // outer query doesn't see a subquery's.
        (
            ALL,
            "SELECT * FROM users WHERE id IN (SELECT user_id FROM orders WHERE |)",
            "cfk",
            &["c:total", "c:email"],
            &[],
        ),
        (
            ALL,
            "SELECT * FROM (SELECT id FROM orders) x WHERE |",
            "fk",
            &[],
            &["c:total"],
        ),
        (ALL, "SELECT * FROM (|", "k", &["k:SELECT"], &[]),
        (
            ALL,
            "SELECT * FROM generate_series(1, 3) g WHERE |",
            "fk",
            &[],
            &[],
        ),
        // INSERT column lists.
        (ALL, "INSERT INTO users (|", "c", &["c:email"], &["c:total"]),
        (
            ALL,
            "INSERT INTO users (id, |",
            "c",
            &["c:name"],
            &["c:id2"],
        ),
        (
            ALL,
            "INSERT INTO sales.invoices (|",
            "c",
            &["c:Amount Due"],
            &[],
        ),
        (
            ALL,
            "INSERT INTO users (id) VALUES (|",
            "fk",
            &["f:count"],
            &[],
        ),
        // After a value: keywords.
        (
            ALL,
            "SELECT id FROM users |",
            "k",
            &["k:WHERE", "k:JOIN", "k:ORDER"],
            &[],
        ),
        (
            ALL,
            "SELECT id FROM users WHERE name |",
            "k",
            &["k:LIKE", "k:IS"],
            &[],
        ),
        (
            ALL,
            "SELECT id FROM users ORDER BY name |",
            "k",
            &["k:DESC"],
            &[],
        ),
        // Nothing in strings, comments and numbers.
        (ALL, "SELECT 'FROM |", "", &[], &[]),
        (ALL, "SELECT 'a|b' FROM users", "", &[], &[]),
        (ALL, "SELECT 1 -- FROM |", "", &[], &[]),
        (ALL, "SELECT 1 /* FROM |", "", &[], &[]),
        (ALL, "SELECT /* FROM | */ 1", "", &[], &[]),
        (ALL, "SELECT * FROM users WHERE id = 1|", "", &[], &[]),
        // Dialect quoting.
        (PG, "SELECT * FROM \"Mi|", "tv", &["t:Mixed"], &["t:users"]),
        (PG, "SELECT $$ FROM |$$", "", &[], &[]),
        (PG, "SELECT E'it\\' FROM |", "", &[], &[]),
        (MY, "SELECT * FROM `us|", "tv", &["t:users"], &[]),
        (MY, "SELECT 1 # FROM |", "", &[], &[]),
        (MY, "SELECT * FROM users WHERE name = \"x |", "", &[], &[]),
        (LITE, "SELECT * FROM [us|", "tv", &["t:users"], &[]),
        (
            LITE,
            "SELECT \"Amount Due\" FROM sales.invoices WHERE \"Am|",
            "c",
            &["c:Amount Due"],
            &[],
        ),
    ];

    #[test]
    fn every_case_on_every_dialect_it_names() {
        assert!(CASES.len() >= 40);
        let mut failed = Vec::new();
        for (products, sql, kinds, has, not) in CASES {
            for p in *products {
                let c = at(*p, sql);
                let got: Vec<String> = c.items.iter().map(tag).collect();
                for g in &got {
                    if !kinds.contains(&g[..1]) {
                        failed.push(format!("{p:?} {sql:?}: {g} offered, want only {kinds:?}"));
                    }
                }
                for h in *has {
                    if !got.iter().any(|g| g == h) {
                        failed.push(format!("{p:?} {sql:?}: no {h}"));
                    }
                }
                for n in *not {
                    if got.iter().any(|g| g == n) {
                        failed.push(format!("{p:?} {sql:?}: {n} offered"));
                    }
                }
            }
        }
        failed.dedup();
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    #[test]
    fn the_word_at_the_cursor_is_replaced() {
        let c = at(Product::Postgres, "sel|");
        assert_eq!(c.replace, 0..3);
        // Typed in lower case: inserted in lower case.
        assert_eq!(c.items[0].insert, "select");
        let c = at(Product::Postgres, "SEL|ECT");
        assert_eq!(c.replace, 0..6);
        assert_eq!(c.items[0].insert, "SELECT");
        let c = at(Product::Postgres, "SELECT u.| FROM users u");
        assert_eq!(c.replace, 9..9);
        let c = at(Product::Postgres, "SELECT * FROM \"Mi|");
        assert_eq!(c.replace, 14..17);
    }

    fn insert(c: &Completion, tag_: &str) -> String {
        c.items
            .iter()
            .find(|s| tag(s) == tag_)
            .unwrap()
            .insert
            .clone()
    }

    #[test]
    fn names_are_quoted_where_needed() {
        let pg = at(Product::Postgres, "SELECT * FROM |");
        assert_eq!(insert(&pg, "t:users"), "users");
        assert_eq!(insert(&pg, "t:Mixed"), "\"Mixed\"");
        // Outside the default schema: qualified.
        assert_eq!(insert(&pg, "t:invoices"), "sales.invoices");
        let pg = at(Product::Postgres, "SELECT i.| FROM sales.invoices i");
        assert_eq!(insert(&pg, "c:Amount Due"), "\"Amount Due\"");
        assert_eq!(insert(&pg, "c:id"), "id");
        let my = at(Product::MySql, "SELECT i.| FROM sales.invoices i");
        assert_eq!(insert(&my, "c:Amount Due"), "`Amount Due`");
        // A quote already typed: the name comes quoted.
        let pg = at(Product::Postgres, "SELECT * FROM \"us|");
        assert_eq!(insert(&pg, "t:users"), "\"users\"");
    }

    #[test]
    fn columns_say_their_table_and_unloaded_ones_are_asked_for() {
        let c = at(
            Product::Postgres,
            "SELECT | FROM users u JOIN active_users a ON true",
        );
        let id = c.items.iter().find(|s| tag(s) == "c:id").unwrap();
        assert_eq!(id.detail.as_deref(), Some("u"));
        assert_eq!(
            c.missing,
            vec![TableRef {
                database: None,
                schema: Some("public".into()),
                name: "active_users".into(),
            }]
        );
        let c = at(Product::Postgres, "SELECT a.| FROM active_users a");
        assert!(c.items.is_empty());
        assert_eq!(c.missing.len(), 1);
        // Tables out of scope aren't asked for.
        let c = at(Product::Postgres, "SELECT | FROM users");
        assert!(c.missing.is_empty());
    }

    #[test]
    fn any_cursor_on_any_text_answers() {
        let sql =
            "SELECT \"a\".b, 'x''y' FROM s.t AS \"q\" WHERE (c = $1) -- é\n; INSERT INTO `t` (a, ";
        for p in ALL {
            for cursor in 0..=sql.len() + 2 {
                complete(&d(*p), sql, cursor, &index());
            }
        }
    }
}
