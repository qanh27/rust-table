//! Document values: a MongoDB value that isn't a string, kept as typed BSON
//! so an edit writes back the same type, and MongoDB's commands.
//!
//! The grid shows them as the MongoDB shell prints them: `ObjectId("…")`,
//! `ISODate("…")`, documents and arrays as one-line JSON with those forms
//! inside.

use std::fmt::Write as _;
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use bson;
use bson::Bson as Raw;

/// A typed BSON value. Equal and hashed by its canonical Extended JSON,
/// which keeps every type apart (an int 1 is not a double 1); stored as
/// that text where values are saved (the audit log).
#[derive(Debug, Clone)]
pub struct Bson(pub Raw);

impl Bson {
    /// Canonical Extended JSON: exact, and types spelled out.
    pub fn canonical(&self) -> String {
        self.0.clone().into_canonical_extjson().to_string()
    }

    /// The shell's one-line form.
    pub fn shell(&self) -> String {
        let mut out = String::new();
        shell_into(&self.0, &mut out);
        out
    }

    /// For reading at length (the cell viewer): a document or an array
    /// as indented relaxed Extended JSON, anything else in shell form.
    pub fn pretty(&self) -> String {
        match &self.0 {
            Raw::Document(_) | Raw::Array(_) => {
                let json = self.0.clone().into_relaxed_extjson();
                serde_json::to_string_pretty(&json).unwrap_or_else(|_| self.shell())
            }
            _ => self.shell(),
        }
    }

    /// The type's name as `$type` and the Structure tab call it.
    pub fn type_name(&self) -> &'static str {
        type_name(&self.0)
    }
}

impl PartialEq for Bson {
    fn eq(&self, other: &Self) -> bool {
        self.canonical() == other.canonical()
    }
}

impl Eq for Bson {}

impl Hash for Bson {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.canonical().hash(state);
    }
}

impl Serialize for Bson {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.canonical())
    }
}

impl<'de> Deserialize<'de> for Bson {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        let json: serde_json::Value =
            serde_json::from_str(&text).map_err(serde::de::Error::custom)?;
        Raw::try_from(json)
            .map(Bson)
            .map_err(serde::de::Error::custom)
    }
}

/// `$type`'s name for a value.
pub fn type_name(v: &Raw) -> &'static str {
    match v {
        Raw::Double(_) => "double",
        Raw::String(_) => "string",
        Raw::Array(_) => "array",
        Raw::Document(_) => "object",
        Raw::Boolean(_) => "bool",
        Raw::Null => "null",
        Raw::RegularExpression(_) => "regex",
        Raw::JavaScriptCode(_) => "javascript",
        Raw::JavaScriptCodeWithScope(_) => "javascriptWithScope",
        Raw::Int32(_) => "int",
        Raw::Int64(_) => "long",
        Raw::Timestamp(_) => "timestamp",
        Raw::Binary(_) => "binData",
        Raw::ObjectId(_) => "objectId",
        Raw::DateTime(_) => "date",
        Raw::Symbol(_) => "symbol",
        Raw::Decimal128(_) => "decimal",
        Raw::Undefined => "undefined",
        Raw::MaxKey => "maxKey",
        Raw::MinKey => "minKey",
        Raw::DbPointer(_) => "dbPointer",
    }
}

fn json_string(s: &str, out: &mut String) {
    // serde_json's escaping: the JSON form the shell prints.
    out.push_str(&serde_json::Value::String(s.to_string()).to_string());
}

/// A key, bare when the shell would print it so.
fn key(k: &str, out: &mut String) {
    let bare = !k.is_empty()
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        && !k.starts_with(|c: char| c.is_ascii_digit());
    if bare {
        out.push_str(k);
    } else {
        json_string(k, out);
    }
}

fn shell_into(v: &Raw, out: &mut String) {
    match v {
        Raw::Double(x) => {
            if x.is_finite() {
                let _ = write!(out, "{x}");
            } else if x.is_nan() {
                out.push_str("NaN");
            } else if *x > 0. {
                out.push_str("Infinity");
            } else {
                out.push_str("-Infinity");
            }
        }
        Raw::String(s) => json_string(s, out),
        Raw::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                shell_into(item, out);
            }
            out.push(']');
        }
        Raw::Document(d) => {
            if d.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{ ");
            for (i, (k, item)) in d.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                key(k, out);
                out.push_str(": ");
                shell_into(item, out);
            }
            out.push_str(" }");
        }
        Raw::Boolean(b) => {
            let _ = write!(out, "{b}");
        }
        Raw::Null => out.push_str("null"),
        Raw::RegularExpression(r) => {
            let _ = write!(out, "/{}/{}", r.pattern, r.options);
        }
        Raw::JavaScriptCode(code) => {
            out.push_str("Code(");
            json_string(code, out);
            out.push(')');
        }
        Raw::JavaScriptCodeWithScope(c) => {
            out.push_str("Code(");
            json_string(&c.code, out);
            out.push_str(", ");
            shell_into(&Raw::Document(c.scope.clone()), out);
            out.push(')');
        }
        Raw::Int32(n) => {
            let _ = write!(out, "{n}");
        }
        Raw::Int64(n) => {
            let _ = write!(out, "{n}");
        }
        Raw::Timestamp(t) => {
            let _ = write!(out, "Timestamp({{ t: {}, i: {} }})", t.time, t.increment);
        }
        Raw::Binary(b) => {
            if b.subtype == bson::spec::BinarySubtype::Uuid && b.bytes.len() == 16 {
                let h = crate::value::hex_digits(&b.bytes).to_ascii_lowercase();
                let _ = write!(
                    out,
                    "UUID(\"{}-{}-{}-{}-{}\")",
                    &h[0..8],
                    &h[8..12],
                    &h[12..16],
                    &h[16..20],
                    &h[20..32]
                );
            } else {
                let sub: u8 = b.subtype.into();
                let _ = write!(out, "BinData({sub}, \"{}\")", base64(&b.bytes));
            }
        }
        Raw::ObjectId(id) => {
            let _ = write!(out, "ObjectId(\"{}\")", id.to_hex());
        }
        Raw::DateTime(d) => match d.try_to_rfc3339_string() {
            Ok(s) => {
                let _ = write!(out, "ISODate(\"{s}\")");
            }
            Err(_) => {
                let _ = write!(out, "new Date({})", d.timestamp_millis());
            }
        },
        Raw::Symbol(s) => json_string(s, out),
        Raw::Decimal128(d) => {
            let _ = write!(out, "Decimal128(\"{d}\")");
        }
        Raw::Undefined => out.push_str("undefined"),
        Raw::MaxKey => out.push_str("MaxKey()"),
        Raw::MinKey => out.push_str("MinKey()"),
        Raw::DbPointer(_) => out.push_str("DBPointer()"),
    }
}

/// Standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ABC[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The category the app files a BSON type under (`$type`'s name), so
/// filters and editors treat the field as they would a column.
pub fn category(type_name: &str) -> crate::TypeCategory {
    use crate::TypeCategory as C;
    match type_name {
        "string" | "symbol" => C::Text,
        "int" | "long" | "double" | "decimal" => C::Numeric,
        "date" | "timestamp" => C::DateTime,
        "bool" => C::Bool,
        "objectId" => C::Uuid,
        "object" => C::Json,
        "array" => C::Array,
        "binData" => C::Binary,
        _ => C::Other,
    }
}

/// A field's type from its values' types (`null` and missing left out):
/// the one type, or "mixed" when they differ.
pub fn field_type<'a>(types: impl IntoIterator<Item = &'a str>) -> crate::ColumnType {
    let mut seen: Option<&str> = None;
    let mut mixed = false;
    for t in types {
        if t == "null" {
            continue;
        }
        match seen {
            None => seen = Some(t),
            Some(s) if s != t => mixed = true,
            Some(_) => {}
        }
    }
    let name = match (seen, mixed) {
        (_, true) => "mixed",
        (Some(t), false) => t,
        (None, false) => "null",
    };
    crate::ColumnType {
        engine_name: name.to_string(),
        category: if mixed {
            crate::TypeCategory::Other
        } else {
            category(name)
        },
    }
}

/// A document's field as a cell: a string as text, `null` as NULL, an
/// absent field as missing, anything else typed.
pub fn field_value(v: Option<&Raw>) -> crate::Value {
    match v {
        None => crate::Value::Missing,
        Some(Raw::Null) => crate::Value::Null,
        Some(Raw::String(s)) => crate::Value::Text(s.as_str().into()),
        Some(v) => crate::Value::bson(v.clone()),
    }
}

/// A cell as BSON, the reverse of [`field_value`]; `None` for missing.
/// Bytes are generic binary; a cut value is its prefix.
pub fn cell_bson(v: &crate::Value) -> Option<Raw> {
    use crate::Value;
    Some(match v {
        Value::Missing => return None,
        Value::Null => Raw::Null,
        Value::Text(t) => Raw::String(t.to_string()),
        Value::Truncated { prefix, .. } => Raw::String(prefix.to_string()),
        Value::Bytes(b) => Raw::Binary(bson::Binary {
            subtype: bson::spec::BinarySubtype::Generic,
            bytes: b.to_vec(),
        }),
        Value::Bson(b) => b.0.clone(),
    })
}

/// A row under `names` as the document it came from (missing fields left
/// out).
pub fn row_document(names: &[String], row: &[crate::Value]) -> bson::Document {
    names
        .iter()
        .zip(row)
        .filter_map(|(n, v)| Some((n.clone(), cell_bson(v)?)))
        .collect()
}

/// The type an edit of a field writes: the loaded value's own (a string
/// stays a string), else the field's one sampled type, else a string.
/// `None` for a type typed text can't stand for (binary, timestamps,
/// regular expressions…).
pub fn edit_type(loaded: &crate::Value, field: &crate::ColumnType) -> Option<&'static str> {
    use crate::Value;
    let name = match loaded {
        Value::Text(_) => "string",
        Value::Bson(b) => b.type_name(),
        Value::Null | Value::Missing => match field.engine_name.as_str() {
            "mixed" | "null" => "string",
            t => t,
        },
        Value::Bytes(_) | Value::Truncated { .. } => return None,
    };
    EDITABLE.iter().copied().find(|t| *t == name)
}

/// The types [`typed`] reads.
const EDITABLE: &[&str] = &[
    "string", "int", "long", "double", "decimal", "bool", "date", "objectId", "object", "array",
];

/// The text an editor opens with for a field's value: a number's digits,
/// a date as RFC 3339, an id's hex, a document or an array as indented
/// JSON; nothing for null or missing.
pub fn edit_text(v: &crate::Value) -> String {
    use crate::Value;
    match v {
        Value::Null | Value::Missing => String::new(),
        Value::Text(t) => t.to_string(),
        Value::Truncated { prefix, .. } => prefix.to_string(),
        Value::Bytes(_) => String::new(),
        Value::Bson(b) => match &b.0 {
            Raw::Int32(n) => n.to_string(),
            Raw::Int64(n) => n.to_string(),
            Raw::Double(n) => n.to_string(),
            Raw::Decimal128(n) => n.to_string(),
            Raw::Boolean(x) => x.to_string(),
            Raw::DateTime(d) => d.try_to_rfc3339_string().unwrap_or_else(|_| b.shell()),
            Raw::ObjectId(id) => id.to_hex(),
            _ => b.pretty(),
        },
    }
}

/// Text typed into a field of type `type_name` (as [`edit_type`] gave
/// it) as the value it writes; the error names what it isn't.
pub fn typed(type_name: &str, text: &str) -> Result<crate::Value, &'static str> {
    use crate::Value;
    let t = text.trim();
    let raw = match type_name {
        "string" => return Ok(Value::text(text)),
        "int" => Raw::Int32(t.parse().map_err(|_| "Not an int (32-bit integer)")?),
        "long" => Raw::Int64(t.parse().map_err(|_| "Not a long (64-bit integer)")?),
        "double" => Raw::Double(
            t.parse::<f64>()
                .ok()
                .filter(|_| !t.is_empty())
                .ok_or("Not a number")?,
        ),
        "decimal" => Raw::Decimal128(t.parse().map_err(|_| "Not a decimal")?),
        "bool" => Raw::Boolean(match t {
            "true" => true,
            "false" => false,
            _ => return Err("Not true or false"),
        }),
        "date" => Raw::DateTime(date(t).ok_or("Not a date: 2024-05-01T09:30:00Z")?),
        "objectId" => Raw::ObjectId(
            bson::oid::ObjectId::parse_str(t).map_err(|_| "Not an ObjectId: 24 hex digits")?,
        ),
        "object" | "array" => {
            let json: serde_json::Value = serde_json::from_str(text).map_err(|_| "Not JSON")?;
            match (type_name, Raw::try_from(json)) {
                ("object", Ok(d @ Raw::Document(_))) => d,
                ("array", Ok(a @ Raw::Array(_))) => a,
                ("object", _) => return Err("Not a JSON object"),
                _ => return Err("Not a JSON array"),
            }
        }
        _ => return Err("This type can't be typed"),
    };
    Ok(Value::bson(raw))
}

/// RFC 3339, or a day (midnight UTC), or a day and a time (UTC).
fn date(t: &str) -> Option<bson::DateTime> {
    if let Ok(d) = bson::DateTime::parse_rfc3339_str(t) {
        return Some(d);
    }
    let full = match t.len() {
        10 => format!("{t}T00:00:00Z"),
        _ => format!("{}Z", t.replacen(' ', "T", 1)),
    };
    bson::DateTime::parse_rfc3339_str(full).ok()
}

/// One MongoDB database command, run as `runCommand` on `database`:
/// `find`, `aggregate`, `count`, `listCollections`, `update`… Built only in
/// rt-nosql; its values stay typed BSON, never spliced into text.
#[derive(Debug, Clone, PartialEq)]
pub struct MongoCommand {
    pub database: String,
    pub command: bson::Document,
}

impl MongoCommand {
    /// The command's name: its first key.
    pub fn name(&self) -> &str {
        self.command.keys().next().map_or("", String::as_str)
    }

    /// The whole command as it runs: `db.runCommand({ … })` against its
    /// database, values and all (the review sheet, Copy).
    pub fn text(&self) -> String {
        format!(
            "use {}; db.runCommand({})",
            self.database,
            Bson(Raw::Document(self.command.clone())).shell()
        )
    }

    /// As the query log keeps it: [`text`](Self::text) with each value
    /// that may come from the data as `?`, and those values in order, as
    /// SQL keeps its text and its bound values apart. Kept as written: the
    /// command's name and collection, its top-level options (`limit`,
    /// `skip`…), `sort` and `projection`, every key, and `$` paths
    /// (`"$name"`).
    pub fn logged(&self) -> (String, Vec<crate::Value>) {
        let mut out = format!("use {}; db.runCommand(", self.database);
        let mut values = Vec::new();
        out.push_str(if self.command.is_empty() { "{}" } else { "{ " });
        for (i, (k, v)) in self.command.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            key(k, &mut out);
            out.push_str(": ");
            let whole = i == 0
                || matches!(k.as_str(), "sort" | "projection")
                || !matches!(v, Raw::Document(_) | Raw::Array(_));
            if whole {
                shell_into(v, &mut out);
            } else {
                hidden_into(v, &mut out, &mut values);
            }
        }
        if !self.command.is_empty() {
            out.push_str(" }");
        }
        out.push(')');
        (out, values)
    }
}

/// `v` in shell form with every value but `$` paths as `?`, pushed to
/// `values` as cells.
fn hidden_into(v: &Raw, out: &mut String, values: &mut Vec<crate::Value>) {
    match v {
        Raw::Document(d) if d.is_empty() => out.push_str("{}"),
        Raw::Document(d) => {
            out.push_str("{ ");
            for (i, (k, item)) in d.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                key(k, out);
                out.push_str(": ");
                hidden_into(item, out, values);
            }
            out.push_str(" }");
        }
        Raw::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                hidden_into(item, out, values);
            }
            out.push(']');
        }
        Raw::String(s) if s.starts_with('$') => json_string(s, out),
        v => {
            out.push('?');
            values.push(field_value(Some(v)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bson::{doc, oid::ObjectId};

    #[test]
    fn values_print_as_the_shell_does() {
        let id = ObjectId::parse_str("65a1b2c3d4e5f60718293a4b").unwrap();
        let when = bson::DateTime::from_millis(1_700_000_000_000);
        let d = doc! {
            "_id": id,
            "name": "Ada \"L\"",
            "n": 3_i32,
            "big": 9_000_000_000_i64,
            "x": 1.5,
            "at": when,
            "tags": ["a", 2_i32],
            "has space": Raw::Null,
            "empty": {},
        };
        assert_eq!(
            Bson(Raw::Document(d)).shell(),
            r#"{ _id: ObjectId("65a1b2c3d4e5f60718293a4b"), name: "Ada \"L\"", n: 3, big: 9000000000, x: 1.5, at: ISODate("2023-11-14T22:13:20Z"), tags: ["a", 2], "has space": null, empty: {} }"#
        );
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
    }

    #[test]
    fn types_stay_apart_and_round_trip() {
        assert_ne!(Bson(Raw::Int32(1)), Bson(Raw::Double(1.)));
        assert_ne!(Bson(Raw::Int32(1)), Bson(Raw::Int64(1)));
        assert_eq!(Bson(Raw::Int64(7)), Bson(Raw::Int64(7)));
        let v = Bson(Raw::Document(
            doc! { "d": bson::Decimal128::from_bytes([1; 16]), "l": 5_i64 },
        ));
        let json = serde_json::to_string(&v).unwrap();
        let back: Bson = serde_json::from_str(&json).unwrap();
        assert_eq!(back, v);
        assert_eq!(v.type_name(), "object");
    }

    #[test]
    fn fields_become_cells_and_types() {
        use crate::{TypeCategory, Value};
        let d = doc! { "s": "x", "n": Raw::Null, "i": 4_i32 };
        assert_eq!(field_value(d.get("s")), Value::text("x"));
        assert_eq!(field_value(d.get("n")), Value::Null);
        assert_eq!(field_value(d.get("gone")), Value::Missing);
        assert_eq!(field_value(d.get("i")), Value::bson(Raw::Int32(4)));
        let t = field_type(["int", "null", "int"]);
        assert_eq!(
            (t.engine_name.as_str(), t.category),
            ("int", TypeCategory::Numeric)
        );
        assert_eq!(field_type(["int", "string"]).engine_name, "mixed");
        assert_eq!(field_type([]).engine_name, "null");
        let names = ["s".to_string(), "n".into(), "i".into(), "gone".into()];
        let row: Vec<Value> = names.iter().map(|n| field_value(d.get(n))).collect();
        assert_eq!(row_document(&names, &row), d);
    }

    #[test]
    fn a_command_names_itself_and_logs_as_run_command() {
        let c = MongoCommand {
            database: "shop".into(),
            command: doc! { "find": "orders", "limit": 2_i32 },
        };
        assert_eq!(c.name(), "find");
        assert_eq!(
            c.text(),
            r#"use shop; db.runCommand({ find: "orders", limit: 2 })"#
        );
    }

    #[test]
    fn edits_keep_the_fields_type() {
        use crate::{ColumnType, Value};
        let ty = |name: &str| ColumnType {
            engine_name: name.into(),
            category: category(name),
        };
        let int = Value::bson(Raw::Int32(4));
        assert_eq!(edit_type(&int, &ty("mixed")), Some("int"));
        assert_eq!(edit_type(&Value::text("x"), &ty("int")), Some("string"));
        assert_eq!(edit_type(&Value::Missing, &ty("date")), Some("date"));
        assert_eq!(edit_type(&Value::Null, &ty("mixed")), Some("string"));
        let bin = Value::bson(Raw::Binary(bson::Binary {
            subtype: bson::spec::BinarySubtype::Generic,
            bytes: vec![1],
        }));
        assert_eq!(edit_type(&bin, &ty("binData")), None);
        assert_eq!(typed("int", " 7 "), Ok(Value::bson(Raw::Int32(7))));
        assert!(typed("int", "9000000000").is_err());
        assert_eq!(
            typed("long", "9000000000"),
            Ok(Value::bson(Raw::Int64(9_000_000_000)))
        );
        assert_eq!(typed("string", " a "), Ok(Value::text(" a ")));
        assert!(typed("double", "").is_err());
        let when = Value::bson(Raw::DateTime(bson::DateTime::from_millis(
            1_700_000_000_000,
        )));
        assert_eq!(edit_text(&when), "2023-11-14T22:13:20Z");
        assert_eq!(typed("date", "2023-11-14T22:13:20Z"), Ok(when));
        assert_eq!(
            typed("date", "2024-05-01"),
            Ok(Value::bson(Raw::DateTime(
                bson::DateTime::parse_rfc3339_str("2024-05-01T00:00:00Z").unwrap()
            )))
        );
        assert!(typed("objectId", "nope").is_err());
        let obj = typed("object", r#"{"city": "Paris", "n": 2}"#).unwrap();
        assert_eq!(
            obj,
            Value::bson(Raw::Document(doc! { "city": "Paris", "n": 2_i32 }))
        );
        assert!(edit_text(&obj).contains("\"city\": \"Paris\""));
        assert!(typed("object", "[1]").is_err());
        assert!(typed("array", "[1]").is_ok());
    }

    #[test]
    fn the_log_keeps_values_apart() {
        use crate::Value;
        let c = MongoCommand {
            database: "shop".into(),
            command: doc! {
                "update": "people",
                "updates": [{ "q": { "_id": 2_i32, "name": { "$eq": "Ada" } }, "u": { "$set": { "n": Raw::Null } } }],
                "ordered": true,
            },
        };
        let (text, values) = c.logged();
        assert_eq!(
            text,
            r#"use shop; db.runCommand({ update: "people", updates: [{ q: { _id: ?, name: { $eq: ? } }, u: { $set: { n: ? } } }], ordered: true })"#
        );
        assert_eq!(
            values,
            [Value::bson(Raw::Int32(2)), Value::text("Ada"), Value::Null]
        );
        let read = MongoCommand {
            database: "shop".into(),
            command: doc! {
                "aggregate": "people",
                "pipeline": [{ "$project": { "f": { "$objectToArray": "$$ROOT" } } }],
                "sort": { "born": -1_i32 },
                "cursor": {},
            },
        };
        assert_eq!(
            read.logged().0,
            r#"use shop; db.runCommand({ aggregate: "people", pipeline: [{ $project: { f: { $objectToArray: "$$ROOT" } } }], sort: { born: -1 }, cursor: {} })"#
        );
        assert_eq!(crate::Statement::Mongo(c).text(), text);
    }
}
