//! What the cell viewer and the row detail panel show: JSON re-indented and
//! otherwise unchanged, other text as it is, binary as hex lines. Pure, so
//! it is tested without a window.

use rt_core::{TypeCategory, Value};

use crate::model::text::{plural, thousands};

/// The viewer's body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// The grid's NULL word.
    Null,
    /// Mono text, shown as it is.
    Text(String),
    /// 16 bytes a line.
    Hex(Vec<HexLine>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HexLine {
    /// `00000010`, in `faint`.
    pub offset: String,
    /// `DE AD BE EF …`, uppercase, a space between bytes.
    pub hex: String,
    /// The printable ASCII, `.` for the rest.
    pub ascii: String,
}

/// The value as the viewer shows it. JSON is re-indented when the column
/// is JSON, or when text is an object or an array that parses.
pub fn body(value: &Value, category: TypeCategory) -> Body {
    if let Some(b) = pg_bytes(value, category) {
        return Body::Hex(hex_lines(&b));
    }
    match value {
        Value::Null => Body::Null,
        Value::Bytes(b) => Body::Hex(hex_lines(b)),
        // A cut value can't parse; its first part shows as it is.
        Value::Truncated { prefix, .. } => Body::Text(format!("{prefix}…")),
        Value::Text(t) => {
            let looks = matches!(t.trim_start().chars().next(), Some('{' | '['));
            let pretty = (category == TypeCategory::Json || looks)
                .then(|| json(t))
                .flatten();
            Body::Text(pretty.unwrap_or_else(|| t.to_string()))
        }
        Value::Bson(b) => Body::Text(b.pretty()),
        Value::Missing => Body::Text(crate::model::grid::MISSING.to_string()),
    }
}

/// The header's size line: "1,204 characters", "16 bytes", or for a cut
/// value "first 4,096 of 5,242,880 characters" (the kept prefix, `CUT_KEEP`
/// bytes, counted in characters).
pub fn size(value: &Value, category: TypeCategory) -> Option<String> {
    if let Some(b) = pg_bytes(value, category) {
        return Some(plural(b.len() as u64, "byte"));
    }
    match value {
        Value::Null | Value::Missing => None,
        Value::Bson(b) => Some(b.type_name().to_string()),
        Value::Text(t) => Some(plural(t.chars().count() as u64, "character")),
        Value::Bytes(b) => Some(plural(b.len() as u64, "byte")),
        Value::Truncated { prefix, total_len } => Some(format!(
            "first {} of {}",
            thousands(prefix.chars().count() as u64),
            plural(u64::from(*total_len), "character")
        )),
    }
}

/// Postgres sends `bytea` as text, `\x` and lowercase hex: its bytes, for
/// a binary column.
fn pg_bytes(value: &Value, category: TypeCategory) -> Option<Vec<u8>> {
    let Value::Text(t) = value else { return None };
    if category != TypeCategory::Binary || !t.starts_with("\\x") {
        return None;
    }
    rt_core::value::unhex(t)
}

/// The value as stored, for Copy: the server's text, binary as `0x` hex.
pub fn stored(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Text(t) => Some(t.to_string()),
        Value::Truncated { prefix, .. } => Some(prefix.to_string()),
        Value::Bytes(_) | Value::Bson(_) => value.grid_text().map(|t| t.into_owned()),
        Value::Missing => None,
    }
}

/// The viewer draws at most this many characters of a text body.
pub const DRAWN_CHARS: usize = 100_000;

/// The part of `text` the viewer draws, and the note under it when that
/// isn't all of it.
pub fn drawn(text: &str) -> (&str, Option<String>) {
    match text.char_indices().nth(DRAWN_CHARS) {
        None => (text, None),
        Some((at, _)) => (
            &text[..at],
            Some(format!(
                "Showing the first {} of {} characters. Copy copies all of it.",
                thousands(DRAWN_CHARS as u64),
                thousands(text.chars().count() as u64)
            )),
        ),
    }
}

/// 16 bytes a line: offset, hex, ASCII.
pub fn hex_lines(bytes: &[u8]) -> Vec<HexLine> {
    bytes
        .chunks(16)
        .enumerate()
        .map(|(i, chunk)| HexLine {
            offset: format!("{:08X}", i * 16),
            hex: chunk
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(" "),
            ascii: chunk
                .iter()
                .map(|&b| {
                    if b.is_ascii_graphic() || b == b' ' {
                        b as char
                    } else {
                        '.'
                    }
                })
                .collect(),
        })
        .collect()
}

/// `text` re-indented two spaces a level, if it is one JSON value (an
/// object or array at the top, or any value when the column is JSON).
/// Only whitespace between tokens changes: keys keep their order and their
/// duplicates, numbers and strings keep every character.
pub fn json(text: &str) -> Option<String> {
    let mut p = Pretty {
        s: text.as_bytes(),
        at: 0,
        out: String::with_capacity(text.len() + text.len() / 4),
    };
    p.value(0)?;
    p.space();
    (p.at == p.s.len()).then_some(p.out)
}

/// Nesting deeper than this isn't shown re-indented (and can't overflow).
const MAX_DEPTH: usize = 512;

struct Pretty<'a> {
    s: &'a [u8],
    at: usize,
    out: String,
}

impl Pretty<'_> {
    fn space(&mut self) {
        while self
            .s
            .get(self.at)
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.at += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.space();
        self.s.get(self.at).copied()
    }

    fn newline(&mut self, depth: usize) {
        self.out.push('\n');
        for _ in 0..depth {
            self.out.push_str("  ");
        }
    }

    /// Copies `s[from..self.at]`, which is whole UTF-8 (token edges are ASCII).
    fn copy(&mut self, from: usize) -> Option<()> {
        self.out
            .push_str(std::str::from_utf8(self.s.get(from..self.at)?).ok()?);
        Some(())
    }

    fn value(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.peek()? {
            b'{' => self.container(depth, b'}', true),
            b'[' => self.container(depth, b']', false),
            b'"' => self.string(),
            _ => self.scalar(),
        }
    }

    fn container(&mut self, depth: usize, close: u8, object: bool) -> Option<()> {
        self.out.push(self.s[self.at] as char);
        self.at += 1;
        if self.peek()? == close {
            self.at += 1;
            self.out.push(close as char);
            return Some(());
        }
        loop {
            self.newline(depth + 1);
            if object {
                if self.peek()? != b'"' {
                    return None;
                }
                self.string()?;
                if self.peek()? != b':' {
                    return None;
                }
                self.at += 1;
                self.out.push_str(": ");
            }
            self.value(depth + 1)?;
            match self.peek()? {
                b',' => {
                    self.at += 1;
                    self.out.push(',');
                }
                b if b == close => {
                    self.at += 1;
                    self.newline(depth);
                    self.out.push(close as char);
                    return Some(());
                }
                _ => return None,
            }
        }
    }

    /// A string, escapes and all, copied as written.
    fn string(&mut self) -> Option<()> {
        let from = self.at;
        self.at += 1;
        loop {
            match *self.s.get(self.at)? {
                b'"' => break,
                b'\\' => self.at += 2,
                b if b < 0x20 => return None,
                _ => self.at += 1,
            }
        }
        self.at += 1;
        self.copy(from)
    }

    /// `true`, `false`, `null` or a number, copied as written.
    fn scalar(&mut self) -> Option<()> {
        let from = self.at;
        while self
            .s
            .get(self.at)
            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'.'))
        {
            self.at += 1;
        }
        let token = std::str::from_utf8(&self.s[from..self.at]).ok()?;
        (matches!(token, "true" | "false" | "null") || rt_service::formats::is_json_number(token))
            .then_some(())?;
        self.copy(from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_reindented_and_nothing_else_changes() {
        let stored = r#"{"id": 12345678901234567890123.4500, "id":2,"tags":["a","b \"q\" ,{"],"n":{},"e":[], "x": -1.5E+300, "u":"éé"}"#;
        assert_eq!(
            json(stored).as_deref(),
            Some(
                r#"{
  "id": 12345678901234567890123.4500,
  "id": 2,
  "tags": [
    "a",
    "b \"q\" ,{"
  ],
  "n": {},
  "e": [],
  "x": -1.5E+300,
  "u": "éé"
}"#
            )
        );
        // Re-indenting a re-indented value changes nothing.
        let once = json(stored).unwrap();
        assert_eq!(json(&once).as_deref(), Some(once.as_str()));
        assert_eq!(
            json("[1,[2,[]]]").as_deref(),
            Some("[\n  1,\n  [\n    2,\n    []\n  ]\n]")
        );
        assert_eq!(json(" 5 ").as_deref(), Some("5"));
    }

    #[test]
    fn what_isnt_json_shows_as_it_is() {
        for bad in [
            "{",
            "{\"a\" 1}",
            "{a: 1}",
            "[1,]",
            "[01]",
            "[1.]",
            "[.5]",
            "[1e]",
            "[tru]",
            "{} {}",
            "\"open",
            "[\"\u{1}\"]",
            "",
            "[1 2]",
        ] {
            assert_eq!(json(bad), None, "{bad:?}");
        }
        let deep = "[".repeat(10_000);
        assert_eq!(json(&deep), None);
        let text = Value::text("{not json} and more\n\tindented");
        assert_eq!(
            body(&text, TypeCategory::Text),
            Body::Text("{not json} and more\n\tindented".into())
        );
        // A plain number in a text column stays as typed; in JSON it's JSON.
        assert_eq!(
            body(&Value::text("1.50"), TypeCategory::Text),
            Body::Text("1.50".into())
        );
        assert_eq!(
            body(&Value::text("{\"a\":1}"), TypeCategory::Text),
            Body::Text("{\n  \"a\": 1\n}".into())
        );
    }

    #[test]
    fn a_long_body_is_drawn_in_part() {
        assert_eq!(drawn("short"), ("short", None));
        let long = "é".repeat(DRAWN_CHARS + 3);
        let (part, note) = drawn(&long);
        assert_eq!(part.chars().count(), DRAWN_CHARS);
        assert_eq!(
            note.as_deref(),
            Some("Showing the first 100,000 of 100,003 characters. Copy copies all of it.")
        );
    }

    #[test]
    fn binary_is_hex_lines_with_ascii() {
        let bytes: Vec<u8> = (0x3e..0x52).chain([0, 0xff]).collect();
        let lines = hex_lines(&bytes);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].offset, "00000000");
        assert_eq!(
            lines[0].hex,
            "3E 3F 40 41 42 43 44 45 46 47 48 49 4A 4B 4C 4D"
        );
        assert_eq!(lines[0].ascii, ">?@ABCDEFGHIJKLM");
        assert_eq!(lines[1].offset, "00000010");
        assert_eq!(lines[1].hex, "4E 4F 50 51 00 FF");
        assert_eq!(lines[1].ascii, "NOPQ..");
        assert_eq!(hex_lines(&[]), Vec::new());
        // Postgres' bytea text, in a binary column only.
        let pg = Value::text("\\xdead00ff");
        let Body::Hex(lines) = body(&pg, TypeCategory::Binary) else {
            panic!("not hex")
        };
        assert_eq!(lines[0].hex, "DE AD 00 FF");
        assert_eq!(size(&pg, TypeCategory::Binary).as_deref(), Some("4 bytes"));
        assert_eq!(
            body(&pg, TypeCategory::Text),
            Body::Text("\\xdead00ff".into())
        );
        for odd in ["\\xdead0", "\\xzz"] {
            assert_eq!(
                body(&Value::text(odd), TypeCategory::Binary),
                Body::Text(odd.into())
            );
        }
    }

    #[test]
    fn size_lines_and_the_value_as_stored() {
        assert_eq!(
            size(&Value::text("é1"), TypeCategory::Text).as_deref(),
            Some("2 characters")
        );
        assert_eq!(
            size(&Value::Bytes(vec![0; 1204].into()), TypeCategory::Binary).as_deref(),
            Some("1,204 bytes")
        );
        assert_eq!(
            size(&Value::Bytes(vec![7].into()), TypeCategory::Binary).as_deref(),
            Some("1 byte")
        );
        let cut = Value::Truncated {
            prefix: "abc".into(),
            total_len: 5_242_880,
        };
        assert_eq!(
            size(&cut, TypeCategory::Text).as_deref(),
            Some("first 3 of 5,242,880 characters")
        );
        assert_eq!(size(&Value::Null, TypeCategory::Text), None);
        assert_eq!(
            stored(&Value::Bytes(vec![0xde, 0xad].into())).as_deref(),
            Some("0xDEAD")
        );
        assert_eq!(stored(&Value::text(" a\n")).as_deref(), Some(" a\n"));
        assert_eq!(stored(&Value::Null), None);
    }
}
