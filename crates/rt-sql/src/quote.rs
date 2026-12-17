//! The only quoting functions in rust-table. Identifiers are always quoted, so
//! reserved words and odd names need no special case. Values are bound as
//! parameters; literals are only for text the user takes away (export, copy
//! as INSERT, the SQL preview).

use rt_core::TableRef;
use rt_core::value::hex_digits as hex;

use crate::dialect::{Dialect, LiteralStyle};

/// `name` as a quoted identifier: `"Mixed Case"`, `` `quo``te` ``.
pub fn quote_ident(d: &Dialect, name: &str) -> String {
    let q = d.ident_quote;
    let mut out = String::with_capacity(name.len() + 2);
    out.push(q);
    for c in name.chars() {
        if c == q {
            out.push(q);
        }
        out.push(c);
    }
    out.push(q);
    out
}

/// `name` as Postgres prints it (`pg_get_expr`, a `regclass`): bare when
/// it is lowercase letters, digits and `_` only, else quoted. For matching
/// what the server printed, never for building SQL.
pub fn pg_printed_ident(name: &str) -> String {
    let plain = name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if plain {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

/// `text` as Postgres prints a string literal in an expression: `'it''s'`.
/// For matching what the server printed, never for building SQL.
pub fn pg_printed_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// An identifier's name from its quoted text: `"a""b"` is `a"b`, `[x]` is
/// `x`. Tolerates a missing closing quote (text being typed). The one
/// reader of quoted names (classify and completion shared two).
pub fn unquote_ident(text: &str) -> String {
    let mut chars = text.chars();
    let Some(open) = chars.next() else {
        return String::new();
    };
    let close = if open == '[' { ']' } else { open };
    let inner: String = chars.collect();
    let inner = inner.strip_suffix(close).unwrap_or(&inner);
    let doubled: String = [close, close].iter().collect();
    inner.replace(&doubled, &close.to_string())
}

/// A table name with its database or schema: `"other schema"."order"`.
pub fn quote_table(d: &Dialect, table: &TableRef) -> String {
    let mut out = String::new();
    for part in [&table.database, &table.schema].into_iter().flatten() {
        out.push_str(&quote_ident(d, part));
        out.push('.');
    }
    out.push_str(&quote_ident(d, &table.name));
    out
}

/// `text` as a string literal that reads back as exactly `text` whatever the
/// session's escaping settings. SQLite text holding NUL comes out as an
/// expression (`'a' || char(0) || 'b'`): fine where a value goes, not where
/// only a literal may.
pub fn quote_literal(d: &Dialect, text: &str) -> String {
    match d.literals {
        // SQLite reads SQL as a C string: a NUL would end it, so NULs are
        // joined in with `char(0)` (still text).
        LiteralStyle::Standard if text.contains('\0') => text
            .split('\0')
            .map(single_quoted)
            .collect::<Vec<_>>()
            .join(" || char(0) || "),
        LiteralStyle::DuckDb if text.contains('\0') => text
            .split('\0')
            .map(single_quoted)
            .collect::<Vec<_>>()
            .join(" || chr(0) || "),
        LiteralStyle::Standard | LiteralStyle::DuckDb => single_quoted(text),
        LiteralStyle::Postgres if text.contains('\\') => {
            let mut out = String::from("E'");
            for c in text.chars() {
                match c {
                    '\'' => out.push_str("''"),
                    '\\' => out.push_str("\\\\"),
                    c => out.push(c),
                }
            }
            out.push('\'');
            out
        }
        LiteralStyle::Postgres => single_quoted(text),
        LiteralStyle::MySql if text.contains(['\\', '\0']) => {
            format!("_utf8mb4 X'{}'", hex(text.as_bytes()))
        }
        LiteralStyle::MySql => single_quoted(text),
    }
}

/// `bytes` as a literal: `'\xDEAD'::bytea` (Postgres, escaped as any text
/// is), `X'DEAD'` (MySQL, SQLite), `'\xDE\xAD'::BLOB` (DuckDB).
pub fn bytes_literal(d: &Dialect, bytes: &[u8]) -> String {
    let hex = hex(bytes);
    match d.literals {
        LiteralStyle::Postgres => format!("{}::bytea", quote_literal(d, &format!("\\x{hex}"))),
        LiteralStyle::Standard | LiteralStyle::MySql => format!("X'{hex}'"),
        // Every byte as `\xHH`, which a BLOB cast reads back.
        LiteralStyle::DuckDb => {
            let escaped: String = bytes.iter().map(|b| format!("\\x{b:02X}")).collect();
            format!("'{escaped}'::BLOB")
        }
    }
}

fn single_quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for c in text.chars() {
        if c == '\'' {
            out.push('\'');
        }
        out.push(c);
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postgres_printed_names_and_literals() {
        assert_eq!(pg_printed_ident("orders_id_seq"), "orders_id_seq");
        assert_eq!(pg_printed_ident("Orders_id_seq"), "\"Orders_id_seq\"");
        assert_eq!(pg_printed_ident("a\"b c"), "\"a\"\"b c\"");
        assert_eq!(pg_printed_literal("it's"), "'it''s'");
        assert_eq!(pg_printed_literal("\"Odd\"_seq"), "'\"Odd\"_seq'");
    }
    use rt_core::{Product, ServerInfo, Version};

    fn dialect(product: Product) -> Dialect {
        Dialect::for_server(&ServerInfo {
            product,
            version: Version::new(16, 0, 0),
        })
        .unwrap()
    }

    /// The awkward names in tests/fixtures/*/keys.sql, quoted per dialect.
    #[test]
    fn identifiers() {
        let pg = dialect(Product::Postgres);
        let my = dialect(Product::MySql);
        let lite = dialect(Product::Sqlite);
        let cases: &[(&str, &str, &str)] = &[
            ("orders", "\"orders\"", "`orders`"),
            ("Mixed Case", "\"Mixed Case\"", "`Mixed Case`"),
            ("select", "\"select\"", "`select`"),
            ("quo\"te", "\"quo\"\"te\"", "`quo\"te`"),
            ("quo`te", "\"quo`te\"", "`quo``te`"),
            ("naïve ünïcode", "\"naïve ünïcode\"", "`naïve ünïcode`"),
            ("with space", "\"with space\"", "`with space`"),
            ("", "\"\"", "``"),
        ];
        for (name, pg_q, my_q) in cases {
            assert_eq!(quote_ident(&pg, name), *pg_q);
            assert_eq!(quote_ident(&lite, name), *pg_q);
            assert_eq!(quote_ident(&my, name), *my_q);
        }
    }

    #[test]
    fn tables() {
        let pg = dialect(Product::Postgres);
        let my = dialect(Product::MariaDb);
        assert_eq!(
            quote_table(&pg, &TableRef::in_schema("other schema", "order")),
            "\"other schema\".\"order\""
        );
        assert_eq!(
            quote_table(&pg, &TableRef::new("Mixed Case")),
            "\"Mixed Case\""
        );
        let in_db = TableRef {
            database: Some("shop".into()),
            schema: None,
            name: "order".into(),
        };
        assert_eq!(quote_table(&my, &in_db), "`shop`.`order`");
    }

    #[test]
    fn literals() {
        let pg = dialect(Product::Postgres);
        let my = dialect(Product::MySql);
        let lite = dialect(Product::Sqlite);
        let plain: &[(&str, &str)] = &[
            ("hello", "'hello'"),
            ("", "''"),
            ("it's", "'it''s'"),
            ("''", "''''''"),
            ("line1\nline2\ttab", "'line1\nline2\ttab'"),
            ("emoji 😀 שלום", "'emoji 😀 שלום'"),
            (
                "Robert'); DROP TABLE students;--",
                "'Robert''); DROP TABLE students;--'",
            ),
        ];
        for (text, quoted) in plain {
            for d in [&pg, &my, &lite] {
                assert_eq!(quote_literal(d, text), *quoted, "{:?}", d.server.product);
            }
        }
        assert_eq!(quote_literal(&lite, "a\\b"), "'a\\b'");
        assert_eq!(
            quote_literal(&lite, "a\0'b\0"),
            "'a' || char(0) || '''b' || char(0) || ''"
        );
        assert_eq!(quote_literal(&pg, "a\\b'c"), "E'a\\\\b''c'");
        assert_eq!(quote_literal(&my, "a\\b"), "_utf8mb4 X'615C62'");
        assert_eq!(quote_literal(&my, "nul\0"), "_utf8mb4 X'6E756C00'");
    }
}
