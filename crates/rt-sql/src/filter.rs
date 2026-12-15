//! Filters on a table's rows (M1-40; `docs/planning/04-feature-specs.md` F4):
//! rows of column · operator · value(s), joined by AND or OR. Values are
//! the user's text, bound as parameters and cast to the column's type by
//! the dialect (`Dialect::write_param`); nothing the user types becomes SQL.
//!
//! The one exception is the raw WHERE mode (M2-19): a condition the user
//! writes, taken only as a [`RawWhere`], which checks that the table's
//! SELECT around it is still one statement that only reads.

use rt_core::{ColumnType, TableRef, TypeCategory, Value};

use crate::browse::table_query;
use crate::classify::classify;
use crate::split::split;
use crate::tokens::{TokenKind, tokenize};
use crate::{Dialect, quote_ident};

/// What a filter row asks of its column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    /// Case-insensitive, anywhere in the value as text.
    Contains,
    NotContains,
    /// Case-insensitive, at the start of the value as text.
    StartsWith,
    /// The user's own `LIKE` pattern, case as the server compares.
    Like,
    In,
    Between,
    IsNull,
    IsNotNull,
}

/// How many values an operator takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arity {
    None,
    One,
    Two,
    /// One or more (`IN`); the bar splits the field on commas.
    List,
}

use Op::*;

const ORDERED: &[Op] = &[Eq, Ne, Lt, Gt, Le, Ge, Between, In, IsNull, IsNotNull];
const TEXT: &[Op] = &[
    Contains,
    NotContains,
    StartsWith,
    Eq,
    Ne,
    Like,
    In,
    IsNull,
    IsNotNull,
];
const EXACT: &[Op] = &[Eq, Ne, In, IsNull, IsNotNull];
const BOOL: &[Op] = &[Eq, IsNull, IsNotNull];
const AS_TEXT: &[Op] = &[Contains, NotContains, IsNull, IsNotNull];
const OTHER: &[Op] = &[Contains, NotContains, Eq, Ne, IsNull, IsNotNull];
const NULLS: &[Op] = &[IsNull, IsNotNull];

impl Op {
    /// The operators offered for a column, the default first.
    pub fn for_category(c: TypeCategory) -> &'static [Op] {
        match c {
            TypeCategory::Numeric | TypeCategory::DateTime => ORDERED,
            TypeCategory::Text => TEXT,
            TypeCategory::Enum | TypeCategory::Uuid => EXACT,
            TypeCategory::Bool => BOOL,
            TypeCategory::Json | TypeCategory::Array | TypeCategory::Geometry => AS_TEXT,
            TypeCategory::Other => OTHER,
            TypeCategory::Binary => NULLS,
        }
    }

    pub fn arity(self) -> Arity {
        match self {
            IsNull | IsNotNull => Arity::None,
            Between => Arity::Two,
            In => Arity::List,
            _ => Arity::One,
        }
    }

    /// As the bar shows it (`DESIGN.md`, Filter bar).
    pub fn label(self) -> &'static str {
        match self {
            Eq => "=",
            Ne => "≠",
            Lt => "<",
            Gt => ">",
            Le => "≤",
            Ge => "≥",
            Contains => "contains",
            NotContains => "doesn't contain",
            StartsWith => "starts with",
            Like => "LIKE",
            In => "in",
            Between => "between",
            IsNull => "is NULL",
            IsNotNull => "is not NULL",
        }
    }
}

/// One row of the bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub column: String,
    /// The column's type as the catalog spells it (casts need that).
    pub ty: ColumnType,
    pub op: Op,
    pub values: Vec<String>,
}

impl Filter {
    /// Has every value its operator needs (an incomplete row is skipped).
    pub fn is_complete(&self) -> bool {
        match self.op.arity() {
            Arity::None => true,
            Arity::One => !self.values.is_empty(),
            Arity::Two => self.values.len() >= 2,
            Arity::List => !self.values.is_empty(),
        }
    }
}

/// The bar: its rows, joined by AND, or by OR when `any`; or, in place of
/// them, a raw condition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    pub any: bool,
    pub items: Vec<Filter>,
    /// The raw WHERE mode's condition: while set, the rows take no part.
    pub raw: Option<RawWhere>,
}

impl Filters {
    /// The rows that take part (complete ones; none under a raw condition).
    pub fn active(&self) -> impl Iterator<Item = &Filter> {
        self.items
            .iter()
            .filter(|f| self.raw.is_none() && f.is_complete())
    }

    pub fn is_active(&self) -> bool {
        self.raw.is_some() || self.active().next().is_some()
    }
}

/// A condition the user wrote for the table's `WHERE` (M2-19), checked:
/// inside the table's SELECT it is one statement that only reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawWhere(String);

/// Why a raw condition isn't taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawRefused {
    /// A `;` ends the SELECT: more than one statement.
    Statements,
    /// Not provably read-only: `FOR UPDATE`, `INTO`, a function that may
    /// write (`classify`).
    NotRead,
    Unbalanced,
    /// A quote or comment runs to the end.
    Unclosed,
    /// `?` or `$1`: nothing is bound to them.
    Parameter,
    /// MySQL runs a `/*! … */` comment.
    Executable,
}

impl RawWhere {
    /// `text` as the condition for `table`'s rows, if it passes; `None` for
    /// a blank one (no filter).
    pub fn new(d: &Dialect, table: &TableRef, text: &str) -> Result<Option<Self>, RawRefused> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(None);
        }
        let mut depth = 0i32;
        for t in tokenize(d, text) {
            match t.kind {
                TokenKind::Parameter => return Err(RawRefused::Parameter),
                TokenKind::ExecutableComment => return Err(RawRefused::Executable),
                TokenKind::Punct => match t.text(text) {
                    "(" => depth += 1,
                    ")" => depth -= 1,
                    _ => {}
                },
                _ => {}
            }
            if depth < 0 {
                return Err(RawRefused::Unbalanced);
            }
        }
        // A quote or comment left open swallows the `)` that closes it.
        let closed = format!("{text}\n)");
        let last = tokenize(d, &closed).pop();
        if last.is_none_or(|t| t.kind != TokenKind::Punct || t.start + 1 != closed.len()) {
            return Err(RawRefused::Unclosed);
        }
        if depth != 0 {
            return Err(RawRefused::Unbalanced);
        }
        let raw = RawWhere(text.to_string());
        let filters = Filters {
            raw: Some(raw.clone()),
            ..Filters::default()
        };
        let select = table_query(d, table, &filters, &[], &[], 1, 0);
        let statements = split(d, &select.text);
        if statements.len() != 1 {
            return Err(RawRefused::Statements);
        }
        if !classify(d, &select.text).is_read() {
            return Err(RawRefused::NotRead);
        }
        Ok(Some(raw))
    }

    /// The condition as written (trimmed).
    pub fn text(&self) -> &str {
        &self.0
    }
}

/// The condition for a `WHERE` (without the keyword), its values pushed
/// onto `params` (numbered after those already there); `None` when no row
/// is complete.
pub fn condition(d: &Dialect, filters: &Filters, params: &mut Vec<Value>) -> Option<String> {
    if let Some(raw) = &filters.raw {
        // On lines of its own: a `--` comment ends with its line.
        return Some(format!("(\n{}\n)", raw.0));
    }
    let parts: Vec<String> = filters.active().map(|f| one(d, f, params)).collect();
    match parts.len() {
        0 => None,
        1 => parts.into_iter().next(),
        _ => Some(
            parts
                .iter()
                .map(|p| format!("({p})"))
                .collect::<Vec<_>>()
                .join(if filters.any { " OR " } else { " AND " }),
        ),
    }
}

fn one(d: &Dialect, f: &Filter, params: &mut Vec<Value>) -> String {
    let col = quote_ident(d, &f.column);
    let mut typed = |v: &str| {
        let value = Value::text(&bound(f.ty.category, v));
        let p = d.write_param(params.len() + 1, &f.ty, &value);
        params.push(value);
        p
    };
    let first = f.values.first().map(String::as_str).unwrap_or_default();
    let cmp = |op: &str, p: String| format!("{col} {op} {p}");
    match f.op {
        Eq => cmp("=", typed(first)),
        Ne => cmp("<>", typed(first)),
        Lt => cmp("<", typed(first)),
        Gt => cmp(">", typed(first)),
        Le => cmp("<=", typed(first)),
        Ge => cmp(">=", typed(first)),
        Between => {
            let lo = typed(first);
            let hi = typed(&f.values[1]);
            format!("{col} BETWEEN {lo} AND {hi}")
        }
        In => {
            let list: Vec<String> = f.values.iter().map(|v| typed(v)).collect();
            format!("{col} IN ({})", list.join(", "))
        }
        IsNull => format!("{col} IS NULL"),
        IsNotNull => format!("{col} IS NOT NULL"),
        Like => {
            params.push(Value::text(first));
            format!("{col} LIKE {}", d.param(params.len()))
        }
        Contains | NotContains | StartsWith => {
            let escaped = escape_like(first);
            let pattern = if f.op == StartsWith {
                format!("{escaped}%")
            } else {
                format!("%{escaped}%")
            };
            params.push(Value::text(&pattern));
            let (cast, like) = (d.text_type, d.ci_like);
            let m = format!(
                "CAST({col} AS {cast}) {like} {} ESCAPE '!'",
                d.param(params.len())
            );
            if f.op == NotContains {
                format!("NOT ({m})")
            } else {
                m
            }
        }
    }
}

/// `%`, `_` and the escape character itself, made literal for `ESCAPE '!'`
/// (not a backslash: MySQL reads one in a string literal).
fn escape_like(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for c in v.chars() {
        if matches!(c, '%' | '_' | '!') {
            out.push('!');
        }
        out.push(c);
    }
    out
}

/// A value as bound: booleans as 1 or 0, which every engine reads (MySQL's
/// `TINYINT(1)` would compare the word `true` as 0). Spaces around a
/// number, date, boolean or UUID are dropped; in text they are part of it.
fn bound(c: TypeCategory, v: &str) -> String {
    use TypeCategory::*;
    let v = match c {
        Numeric | DateTime | Bool | Uuid => v.trim(),
        _ => v,
    };
    if c == TypeCategory::Bool {
        match v.to_ascii_lowercase().as_str() {
            "true" | "t" | "yes" | "y" | "1" => return "1".into(),
            "false" | "f" | "no" | "n" | "0" => return "0".into(),
            _ => {}
        }
    }
    v.to_string()
}

#[cfg(test)]
mod tests {
    use rt_core::{Product, ServerInfo, Version};

    use super::*;

    fn dialect(product: Product) -> Dialect {
        Dialect::for_server(&ServerInfo {
            product,
            version: Version::new(16, 0, 0),
        })
    }

    const ENGINES: [Product; 4] = [
        Product::Postgres,
        Product::MySql,
        Product::MariaDb,
        Product::Sqlite,
    ];

    fn raw(p: Product, text: &str) -> Result<Option<RawWhere>, RawRefused> {
        RawWhere::new(&dialect(p), &TableRef::new("t"), text)
    }

    /// M2-19: a raw condition is taken only if the table's SELECT around it
    /// is one statement that only reads; each refusal says why.
    #[test]
    fn raw_conditions_refused_with_a_reason() {
        use RawRefused::*;
        for p in ENGINES {
            for (text, why) in [
                ("1=1; DROP TABLE x", Statements),
                ("id IN (SELECT id FROM t FOR UPDATE)", NotRead),
                ("(id = 1", Unbalanced),
                ("id = 1) OR (1 = 1", Unbalanced),
                ("name = 'open", Unclosed),
                ("id = 1 /* note", Unclosed),
                ("id = ?", Parameter),
            ] {
                assert_eq!(raw(p, text), Err(why), "{p:?}: {text}");
            }
        }
        assert_eq!(
            raw(Product::Postgres, "id = $1"),
            Err(RawRefused::Parameter)
        );
        for p in [Product::MySql, Product::MariaDb] {
            assert_eq!(
                raw(p, "/*! 1=1; DROP TABLE x */ id = 1"),
                Err(RawRefused::Executable),
                "{p:?}"
            );
        }
    }

    #[test]
    fn raw_conditions_taken_and_wrapped() {
        for p in ENGINES {
            let d = dialect(p);
            assert_eq!(raw(p, "   "), Ok(None), "{p:?}: blank is no filter");
            for text in [
                "id > 10 AND name = 'a;b'",
                "id IN (SELECT id FROM t WHERE id < 5)",
                "name LIKE '%x%' -- the rest of the line",
            ] {
                let taken = raw(p, text).unwrap().unwrap();
                assert_eq!(taken.text(), text, "{p:?}");
                let filters = Filters {
                    raw: Some(taken),
                    // Rows under a raw condition take no part.
                    items: vec![f("id", "int", TypeCategory::Numeric, Op::Eq, &["1"])],
                    any: false,
                };
                let mut params = Vec::new();
                assert_eq!(
                    condition(&d, &filters, &mut params),
                    Some(format!("(\n{text}\n)")),
                    "{p:?}"
                );
                assert!(params.is_empty());
                let select = table_query(&d, &TableRef::new("t"), &filters, &[], &[], 10, 0);
                assert_eq!(split(&d, &select.text).len(), 1, "{p:?}: {}", select.text);
            }
        }
    }

    fn f(column: &str, ty: &str, c: TypeCategory, op: Op, values: &[&str]) -> Filter {
        Filter {
            column: column.into(),
            ty: ColumnType {
                engine_name: ty.into(),
                category: c,
            },
            op,
            values: values.iter().map(|v| v.to_string()).collect(),
        }
    }

    fn sql(d: &Dialect, filters: &Filters) -> (Option<String>, Vec<Value>) {
        let mut params = vec![Value::text("earlier")];
        let c = condition(d, filters, &mut params);
        (c, params[1..].to_vec())
    }

    #[test]
    fn rows_become_bound_conditions_per_dialect() {
        let filters = Filters {
            raw: None,
            any: false,
            items: vec![
                f(
                    "total",
                    "numeric(12,2)",
                    TypeCategory::Numeric,
                    Between,
                    &["10", "20.5"],
                ),
                f("name", "text", TypeCategory::Text, Contains, &["50%_off!"]),
                f("paid", "boolean", TypeCategory::Bool, Eq, &[" True "]),
                f(
                    "status",
                    "order_status",
                    TypeCategory::Enum,
                    In,
                    &["paid", "shipped"],
                ),
                // Incomplete: left out.
                f("notes", "text", TypeCategory::Text, Eq, &[]),
                f(
                    "shipped_at",
                    "timestamptz",
                    TypeCategory::DateTime,
                    IsNull,
                    &[],
                ),
            ],
        };
        let (pg, params) = sql(&dialect(Product::Postgres), &filters);
        assert_eq!(
            pg.as_deref(),
            Some(
                r#"("total" BETWEEN $2::text::numeric(12,2) AND $3::text::numeric(12,2)) AND (CAST("name" AS text) ILIKE $4 ESCAPE '!') AND ("paid" = $5::text::boolean) AND ("status" IN ($6::text::order_status, $7::text::order_status)) AND ("shipped_at" IS NULL)"#
            )
        );
        let texts: Vec<_> = params.iter().map(|v| v.as_text().unwrap_or("?")).collect();
        assert_eq!(
            texts,
            ["10", "20.5", "%50!%!_off!!%", "1", "paid", "shipped"]
        );

        let my = Filters {
            raw: None,
            any: true,
            items: filters.items[1..3].to_vec(),
        };
        let (c, _) = sql(&dialect(Product::MySql), &my);
        assert_eq!(
            c.as_deref(),
            Some("(CAST(`name` AS CHAR) LIKE ? ESCAPE '!') OR (`paid` = ?)")
        );
        let one = Filters {
            raw: None,
            any: false,
            items: vec![f("n", "TEXT", TypeCategory::Text, NotContains, &["x"])],
        };
        let (c, _) = sql(&dialect(Product::Sqlite), &one);
        assert_eq!(
            c.as_deref(),
            Some(r#"NOT (CAST("n" AS TEXT) LIKE ? ESCAPE '!')"#)
        );
        assert_eq!(sql(&dialect(Product::Sqlite), &Filters::default()).0, None);
    }

    #[test]
    fn every_category_offers_operators_with_arity() {
        use TypeCategory::*;
        for c in [
            Numeric, Text, Bool, DateTime, Json, Binary, Uuid, Array, Enum, Geometry, Other,
        ] {
            let ops = Op::for_category(c);
            assert!(ops.contains(&IsNull) && ops.contains(&IsNotNull), "{c:?}");
        }
        assert_eq!(Op::for_category(Numeric)[0], Eq);
        assert_eq!(Op::for_category(Text)[0], Contains);
        assert_eq!(Between.arity(), Arity::Two);
        assert_eq!(In.arity(), Arity::List);
        assert!(!f("a", "int", Numeric, Between, &["1"]).is_complete());
    }
}
