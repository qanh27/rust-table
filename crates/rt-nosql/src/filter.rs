//! The filter bar as a MongoDB query document. Each row's text values are
//! read as the field's type (the sampled one): a number for a numeric
//! field, an ObjectId for an ObjectId field, true or false, a date; a value
//! that doesn't read as its type stays text. Text operators (contains,
//! starts with, like) are case-insensitive regular expressions over the
//! escaped text.

use bson::{Bson, Document, doc, oid::ObjectId};
use rt_core::{DbError, TypeCategory};
use rt_sql::filter::{Filter, Filters, Op};

/// The query document for `filters`; empty when none takes part. The raw
/// WHERE mode is SQL's: refused.
pub fn query(filters: &Filters) -> Result<Document, DbError> {
    if filters.raw.is_some() {
        return Err(DbError::other(
            "a raw WHERE condition is SQL; MongoDB's filters are the rows",
        ));
    }
    let parts: Vec<Document> = filters.active().map(condition).collect();
    Ok(match parts.len() {
        0 => Document::new(),
        1 if !filters.any => parts.into_iter().next().unwrap_or_default(),
        _ if filters.any => doc! { "$or": parts },
        _ => doc! { "$and": parts },
    })
}

/// One row of the bar.
fn condition(f: &Filter) -> Document {
    let one = || typed(f, f.values.first().map(String::as_str).unwrap_or(""));
    let text = || f.values.first().cloned().unwrap_or_default();
    let field = f.column.clone();
    let test: Bson = match f.op {
        Op::Eq => one(),
        Op::Ne => doc! { "$ne": one() }.into(),
        Op::Lt => doc! { "$lt": one() }.into(),
        Op::Gt => doc! { "$gt": one() }.into(),
        Op::Le => doc! { "$lte": one() }.into(),
        Op::Ge => doc! { "$gte": one() }.into(),
        Op::Contains => regex(&escape(&text())),
        Op::NotContains => doc! { "$not": regex(&escape(&text())) }.into(),
        Op::StartsWith => regex(&format!("^{}", escape(&text()))),
        Op::Like => regex(&like(&text())),
        Op::In => doc! {
            "$in": f.values.iter().map(|v| typed(f, v)).collect::<Vec<_>>()
        }
        .into(),
        Op::Between => doc! {
            "$gte": one(),
            "$lte": typed(f, f.values.get(1).map(String::as_str).unwrap_or("")),
        }
        .into(),
        // `null` matches a missing field too, as the grid shows both empty.
        Op::IsNull => Bson::Null,
        Op::IsNotNull => doc! { "$ne": Bson::Null }.into(),
    };
    doc! { field: test }
}

fn regex(pattern: &str) -> Bson {
    Bson::RegularExpression(bson::Regex {
        pattern: pattern.to_string(),
        options: "i".to_string(),
    })
}

/// `text` matched literally in a regular expression.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if "\\^$.|?*+()[]{}/-".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A LIKE pattern as an anchored regular expression: `%` any run, `_` one
/// character, `\` escapes the next.
fn like(pattern: &str) -> String {
    let mut out = String::from("^");
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '%' => out.push_str(".*"),
            '_' => out.push('.'),
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push_str(&escape(&next.to_string()));
                }
            }
            c => out.push_str(&escape(&c.to_string())),
        }
    }
    out.push('$');
    out
}

/// `text` as the field's type, where it reads as one.
fn typed(f: &Filter, text: &str) -> Bson {
    let t = text.trim();
    match (f.ty.category, f.ty.engine_name.as_str()) {
        (TypeCategory::Numeric, _) => {
            if let Ok(i) = t.parse::<i64>() {
                return Bson::Int64(i);
            }
            if let Ok(x) = t.parse::<f64>() {
                return Bson::Double(x);
            }
        }
        (_, "objectId") => {
            if let Ok(id) = ObjectId::parse_str(t) {
                return Bson::ObjectId(id);
            }
        }
        (TypeCategory::Bool, _) => match t.to_ascii_lowercase().as_str() {
            "true" | "1" => return Bson::Boolean(true),
            "false" | "0" => return Bson::Boolean(false),
            _ => {}
        },
        (TypeCategory::DateTime, "date") => {
            if let Ok(d) = bson::DateTime::parse_rfc3339_str(t) {
                return Bson::DateTime(d);
            }
            // A day alone: its midnight, UTC.
            if let Ok(d) = bson::DateTime::parse_rfc3339_str(format!("{t}T00:00:00Z")) {
                return Bson::DateTime(d);
            }
        }
        _ => {}
    }
    Bson::String(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(column: &str, ty: &str, op: Op, values: &[&str]) -> Filter {
        Filter {
            column: column.into(),
            ty: rt_core::document::field_type([ty]),
            op,
            values: values.iter().map(|v| v.to_string()).collect(),
        }
    }

    fn filters(any: bool, items: Vec<Filter>) -> Filters {
        Filters {
            any,
            items,
            raw: None,
        }
    }

    #[test]
    fn rows_become_typed_conditions() {
        let id = "65a1b2c3d4e5f60718293a4b";
        let q = query(&filters(
            false,
            vec![
                row("qty", "int", Op::Ge, &["5"]),
                row("_id", "objectId", Op::Eq, &[id]),
                row("name", "string", Op::Contains, &["a.b"]),
                row("gone", "string", Op::IsNull, &[]),
                row("price", "double", Op::Between, &["1.5", "2"]),
                row("code", "string", Op::Like, &["A_%"]),
                row("ok", "bool", Op::In, &["true", "x"]),
            ],
        ))
        .unwrap();
        let oid = ObjectId::parse_str(id).unwrap();
        assert_eq!(
            q,
            doc! { "$and": [
                { "qty": { "$gte": 5_i64 } },
                { "_id": oid },
                { "name": Bson::RegularExpression(bson::Regex { pattern: "a\\.b".into(), options: "i".into() }) },
                { "gone": Bson::Null },
                { "price": { "$gte": 1.5, "$lte": 2_i64 } },
                { "code": Bson::RegularExpression(bson::Regex { pattern: "^A..*$".into(), options: "i".into() }) },
                { "ok": { "$in": [true, "x"] } },
            ] }
        );
    }

    #[test]
    fn one_row_stands_alone_and_any_is_or() {
        let one = filters(false, vec![row("n", "string", Op::Eq, &["7"])]);
        assert_eq!(query(&one).unwrap(), doc! { "n": "7" });
        let any = filters(
            true,
            vec![
                row("a", "int", Op::Lt, &["1"]),
                row("b", "int", Op::Gt, &["2"]),
            ],
        );
        assert_eq!(
            query(&any).unwrap(),
            doc! { "$or": [ { "a": { "$lt": 1_i64 } }, { "b": { "$gt": 2_i64 } } ] }
        );
        assert_eq!(query(&Filters::default()).unwrap(), Document::new());
    }

    #[test]
    fn a_date_reads_as_a_day_or_a_time() {
        let f = row("at", "date", Op::Gt, &["2024-05-01"]);
        let q = query(&filters(false, vec![f])).unwrap();
        let d = bson::DateTime::parse_rfc3339_str("2024-05-01T00:00:00Z").unwrap();
        assert_eq!(q, doc! { "at": { "$gt": d } });
    }
}
