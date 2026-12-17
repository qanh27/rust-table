//! Text-first values: the client shows what the server sends as
//! text, so nothing is ever rounded or reformatted.

use std::borrow::Cow;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Value {
    Null,
    Text(Arc<str>),
    Bytes(Arc<[u8]>),
    /// A long value cut for the grid; the full value is fetched on demand.
    Truncated {
        prefix: Arc<str>,
        /// In characters. `u32` holds any value a server sends (MySQL's
        /// LONGTEXT is 4 GiB, Postgres's 1 GB) and keeps a `Value` 24
        /// bytes, not 32: a 100k × 50 result holds 38 MB less.
        total_len: u32,
    },
    /// A MongoDB value other than a string (strings are `Text`): typed, so
    /// an edit writes back the same type.
    Bson(Arc<crate::document::Bson>),
    /// A field the document doesn't have, which is not `null`.
    Missing,
}

/// Text over this many bytes (1 MiB) is cut when a page or a query result is
/// read; the cell viewer fetches the rest.
pub const CUT_OVER: usize = 1 << 20;
/// How much of a cut value is kept, in bytes (on a character boundary).
pub const CUT_KEEP: usize = 4096;

/// A bool as servers print it: Postgres `t`/`f`, MySQL and SQLite 1/0,
/// `true`/`false`. The one reader of a server's bools (the editor and JSON
/// export each had one, and differed on case); a filter reads
/// what the user types, which allows more.
pub fn server_bool(text: &str) -> Option<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "t" | "true" | "1" => Some(true),
        "f" | "false" | "0" => Some(false),
        _ => None,
    }
}

impl Value {
    /// `self`, or for text over [`CUT_OVER`] bytes its first [`CUT_KEEP`]
    /// bytes and its length in characters. Binary values stay whole.
    pub fn cut(self) -> Value {
        match self {
            Value::Text(t) if t.len() > CUT_OVER => {
                let mut end = CUT_KEEP;
                while !t.is_char_boundary(end) {
                    end -= 1;
                }
                Value::Truncated {
                    prefix: Arc::from(&t[..end]),
                    total_len: u32::try_from(t.chars().count()).unwrap_or(u32::MAX),
                }
            }
            Value::Bson(b) => {
                let text = b.shell();
                if text.len() > CUT_OVER {
                    Value::Text(text.into()).cut()
                } else {
                    Value::Bson(b)
                }
            }
            v => v,
        }
    }

    /// A typed BSON value.
    pub fn bson(v: bson::Bson) -> Self {
        Value::Bson(Arc::new(crate::document::Bson(v)))
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn text(text: &str) -> Self {
        Value::Text(Arc::from(text))
    }

    /// What the grid shows: the server's text,
    /// binary as `0x` + uppercase hex, a cut value with `…`, BSON as the
    /// shell prints it. `None` is NULL or a missing field, which the grid
    /// draws as a styled word, never as text.
    pub fn grid_text(&self) -> Option<Cow<'_, str>> {
        match self {
            Value::Null | Value::Missing => None,
            Value::Bson(b) => Some(Cow::Owned(b.shell())),
            Value::Text(t) => Some(Cow::Borrowed(t)),
            Value::Bytes(b) => Some(Cow::Owned(hex(b))),
            Value::Truncated { prefix, .. } => Some(Cow::Owned(format!("{prefix}…"))),
        }
    }

    /// The start of [`Self::grid_text`]: its first `chars` characters and
    /// one more when there are more, so a caller cutting at `chars` still
    /// sees that it cuts. Only that much is made: a 4 MiB value's hex
    /// isn't written to show 400 characters of it.
    pub fn grid_prefix(&self, chars: usize) -> Option<Cow<'_, str>> {
        let keep = chars.saturating_add(1);
        let cut = |s: &str| s.char_indices().nth(keep).map_or(s.len(), |(at, _)| at);
        match self {
            Value::Null | Value::Missing => None,
            Value::Bson(b) => {
                let s = b.shell();
                Some(Cow::Owned(s[..cut(&s)].to_string()))
            }
            Value::Text(t) => Some(Cow::Borrowed(&t[..cut(t)])),
            // "0x" then two characters a byte.
            Value::Bytes(b) => Some(Cow::Owned(hex(&b[..b.len().min(keep / 2)]))),
            Value::Truncated { prefix, .. } => {
                let p = &prefix[..cut(prefix)];
                Some(Cow::Owned(format!("{p}…")))
            }
        }
    }

    /// The text of a `Text` value.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Value::Text(t) => Some(t),
            _ => None,
        }
    }
}

/// `0x` and two upper-case hex digits a byte.
fn hex(bytes: &[u8]) -> String {
    format!("0x{}", hex_digits(bytes))
}

/// Two upper-case hex digits a byte, no prefix (the shared encoder:
/// display, Copy, SQL literals).
pub fn hex_digits(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0xF)]));
    }
    out
}

/// `0x` (or Postgres's `\x`) then pairs of hex digits, as bytes; `None`
/// for anything else (the shared decoder: import, the cell viewer).
pub fn unhex(text: &str) -> Option<Vec<u8>> {
    let hex = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("\\x"))?
        .as_bytes();
    if hex.len() % 2 != 0 || !hex.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    hex.chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
        .collect()
}

/// 48210 → "48,210".
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_prefix_is_grid_text_cut() {
        let long = "ab\nc".repeat(100);
        for v in [
            Value::Null,
            Value::text(""),
            Value::text("é😀x"),
            Value::text(&long),
            Value::Bytes(vec![0xde, 0xad, 0x00][..].into()),
            Value::Bytes(vec![9u8; 1000].into()),
            Value::Truncated {
                prefix: long.as_str().into(),
                total_len: 9_999,
            },
        ] {
            for chars in [0, 1, 3, 10, 399] {
                let full = v.grid_text();
                let start = v.grid_prefix(chars);
                let want = full.map(|f| f.chars().take(chars + 1).collect::<String>());
                let got = start.map(|s| s.chars().take(chars + 1).collect::<String>());
                assert_eq!(got, want, "{v:?} {chars}");
            }
        }
        // Only the start is made.
        let big = Value::Bytes(vec![1u8; 1 << 20].into());
        assert!(big.grid_prefix(400).unwrap().len() <= 402);
    }

    #[test]
    fn grid_text() {
        assert_eq!(Value::Null.grid_text(), None);
        assert_eq!(Value::text("").grid_text().as_deref(), Some(""));
        assert_eq!(Value::text("a\tb").grid_text().as_deref(), Some("a\tb"));
        let bytes = Value::Bytes(Arc::from(&[0x00u8, 0xde, 0xad][..]));
        assert_eq!(bytes.grid_text().as_deref(), Some("0x00DEAD"));
        assert_eq!(
            Value::Bytes(Arc::from(&[][..])).grid_text().as_deref(),
            Some("0x")
        );
        let cut = Value::Truncated {
            prefix: Arc::from("abc"),
            total_len: 10,
        };
        assert_eq!(cut.grid_text().as_deref(), Some("abc…"));
    }

    #[test]
    fn only_text_over_the_limit_is_cut() {
        let at = Value::text(&"x".repeat(CUT_OVER));
        assert_eq!(at.clone().cut(), at);
        // 'é' is two bytes: the prefix ends on a character boundary.
        let long = format!("a{}", "é".repeat(CUT_OVER / 2 + 1));
        let Value::Truncated { prefix, total_len } = Value::text(&long).cut() else {
            panic!("not cut")
        };
        assert_eq!(total_len as usize, long.chars().count());
        assert!(long.starts_with(&*prefix) && prefix.len() <= CUT_KEEP);
        assert!(prefix.len() > CUT_KEEP - 2);
        let bytes = Value::Bytes(Arc::from(vec![0u8; CUT_OVER + 1]));
        assert_eq!(bytes.clone().cut(), bytes);
        assert_eq!(Value::Null.cut(), Value::Null);
    }

    /// Every grid cell is one: its size is the grid's memory (`perf`'s
    /// "heap held").
    #[test]
    fn a_value_is_24_bytes() {
        assert_eq!(std::mem::size_of::<Value>(), 24);
    }
}
