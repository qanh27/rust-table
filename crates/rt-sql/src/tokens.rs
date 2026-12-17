//! The SQL tokenizer every text feature shares (split, classify, complete).
//! It never fails and never drops text: tokens are contiguous byte spans that
//! re-join to the input exactly. An unterminated string or comment runs to
//! the end of the input, as the server would read it.

use crate::dialect::{Dialect, Lexical};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Whitespace,
    /// `-- …` or MySQL `# …`, without the line break.
    LineComment,
    BlockComment,
    /// MySQL `/*! … */`: a comment the server runs.
    ExecutableComment,
    /// `'…'`, MySQL `"…"`, Postgres `E'…'` and `$tag$…$tag$`.
    String,
    /// `"…"`, `` `…` ``, `[…]` as the dialect quotes identifiers.
    QuotedIdent,
    /// A keyword or plain identifier.
    Word,
    Number,
    /// `?`, or Postgres `$1`.
    Parameter,
    /// Any other single character: `;`, `(`, `,`, `.`, operators.
    Punct,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub start: usize,
    pub end: usize,
}

impl Token {
    pub fn text<'a>(&self, sql: &'a str) -> &'a str {
        &sql[self.start..self.end]
    }

    /// Whitespace and comments: what statements may be wrapped in.
    pub fn is_trivia(&self) -> bool {
        matches!(
            self.kind,
            TokenKind::Whitespace | TokenKind::LineComment | TokenKind::BlockComment
        )
    }
}

pub fn tokenize(d: &Dialect, sql: &str) -> Vec<Token> {
    let lx = &d.lexical;
    let b = sql.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        let c = char_at(sql, i);
        let kind;
        (kind, i) = if c.is_whitespace() {
            (
                TokenKind::Whitespace,
                skip_chars(sql, i, char::is_whitespace),
            )
        } else if (b[i..].starts_with(b"--") && dash_comment(lx, b, i))
            || (c == '#' && lx.hash_comments)
        {
            (TokenKind::LineComment, line_end(b, i))
        } else if (b[i..].starts_with(b"/*!") || b[i..].starts_with(b"/*M!"))
            && lx.executable_comments
        {
            (TokenKind::ExecutableComment, block_comment_end(b, i, false))
        } else if b[i..].starts_with(b"/*") {
            (
                TokenKind::BlockComment,
                block_comment_end(b, i, lx.nested_comments),
            )
        } else if c == '\'' {
            (
                TokenKind::String,
                quoted_end(b, i, b'\'', lx.backslash_escapes),
            )
        } else if c == '"' && lx.double_quote_strings {
            (
                TokenKind::String,
                quoted_end(b, i, b'"', lx.backslash_escapes),
            )
        } else if (c == 'E' || c == 'e') && lx.e_strings && b.get(i + 1) == Some(&b'\'') {
            (TokenKind::String, quoted_end(b, i + 1, b'\'', true))
        } else if c == '$' && lx.dollar_quotes && dollar_tag(b, i).is_some() {
            (TokenKind::String, dollar_quoted_end(b, i))
        } else if let Some(&(_, close)) = lx.ident_quotes.iter().find(|(open, _)| *open == c) {
            // `]` can't be doubled inside `[…]`, but doubling is harmless to read.
            (TokenKind::QuotedIdent, quoted_end(b, i, close as u8, false))
        } else if c == '$' && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
            (
                TokenKind::Parameter,
                skip_bytes(b, i + 1, u8::is_ascii_digit),
            )
        } else if c == '?' {
            (TokenKind::Parameter, i + 1)
        } else if c.is_ascii_digit() || (c == '.' && b.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            (TokenKind::Number, number_end(b, i))
        } else if c.is_alphabetic() || c == '_' {
            (
                TokenKind::Word,
                skip_chars(sql, i, |c| c.is_alphanumeric() || c == '_' || c == '$'),
            )
        } else {
            (TokenKind::Punct, i + c.len_utf8())
        };
        out.push(Token {
            kind,
            start,
            end: i,
        });
    }
    out
}

fn char_at(sql: &str, i: usize) -> char {
    sql[i..].chars().next().unwrap_or('\0')
}

fn skip_chars(sql: &str, i: usize, keep: impl Fn(char) -> bool) -> usize {
    sql[i..]
        .char_indices()
        .find(|&(_, c)| !keep(c))
        .map_or(sql.len(), |(n, _)| i + n)
}

fn skip_bytes(b: &[u8], mut i: usize, keep: impl Fn(&u8) -> bool) -> usize {
    while b.get(i).is_some_and(&keep) {
        i += 1;
    }
    i
}

/// MySQL reads `--` as a comment only before whitespace (or the end):
/// `1--1` is one minus minus one.
fn dash_comment(lx: &Lexical, b: &[u8], i: usize) -> bool {
    !lx.dash_comment_needs_space || b.get(i + 2).is_none_or(|c| c.is_ascii_whitespace())
}

fn line_end(b: &[u8], i: usize) -> usize {
    b[i..]
        .iter()
        .position(|&c| c == b'\n')
        .map_or(b.len(), |n| i + n)
}

fn block_comment_end(b: &[u8], i: usize, nested: bool) -> usize {
    let mut depth = 0usize;
    let mut j = i;
    while j < b.len() {
        if b[j..].starts_with(b"/*") && (nested || depth == 0) {
            depth += 1;
            j += 2;
        } else if b[j..].starts_with(b"*/") {
            depth -= 1;
            j += 2;
            if depth == 0 {
                return j;
            }
        } else {
            j += 1;
        }
    }
    b.len()
}

/// End of a quoted run opened at `i`. A doubled quote stands for itself; with
/// `backslash`, `\` escapes the next byte. Scanning bytes is safe: the quote
/// and backslash are ASCII, which never occur inside a multi-byte character.
fn quoted_end(b: &[u8], i: usize, quote: u8, backslash: bool) -> usize {
    let mut j = i + 1;
    while j < b.len() {
        match b[j] {
            b'\\' if backslash => j += 2,
            c if c == quote => {
                if b.get(j + 1) == Some(&quote) {
                    j += 2;
                } else {
                    return j + 1;
                }
            }
            _ => j += 1,
        }
    }
    b.len()
}

/// The `$tag$` opening at `i`, if there is one: the tag is empty or an
/// identifier that doesn't start with a digit (so `$1` is a parameter).
fn dollar_tag(b: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    if b.get(j).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    while let Some(&c) = b.get(j) {
        if c == b'$' {
            return Some(j + 1);
        }
        if !(c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80) {
            return None;
        }
        j += 1;
    }
    None
}

fn dollar_quoted_end(b: &[u8], i: usize) -> usize {
    let Some(open_end) = dollar_tag(b, i) else {
        return i + 1;
    };
    let tag = &b[i..open_end];
    b[open_end..]
        .windows(tag.len())
        .position(|w| w == tag)
        .map_or(b.len(), |n| open_end + n + tag.len())
}

/// Digits, one decimal point, an exponent; `0x…` and the like run on as
/// alphanumerics, which is enough to keep them one token.
fn number_end(b: &[u8], i: usize) -> usize {
    let mut j = skip_bytes(b, i, |c| c.is_ascii_alphanumeric() || *c == b'_');
    if b.get(j) == Some(&b'.') {
        j = skip_bytes(b, j + 1, u8::is_ascii_digit);
    }
    if matches!(b.get(j), Some(b'e' | b'E')) {
        let k = if matches!(b.get(j + 1), Some(b'+' | b'-')) {
            j + 2
        } else {
            j + 1
        };
        if b.get(k).is_some_and(u8::is_ascii_digit) {
            j = skip_bytes(b, k, u8::is_ascii_digit);
        }
    }
    j
}

/// The token a server's error points at: `position` is 1-based in
/// characters, as `DbError::Syntax` carries it. In whitespace or a comment,
/// the next token; past the end, the last one. A byte range in `sql`.
pub fn error_token(d: &Dialect, sql: &str, position: u32) -> Option<std::ops::Range<usize>> {
    let nth = usize::try_from(position).ok()?.checked_sub(1)?;
    let at = sql.char_indices().nth(nth).map_or(sql.len(), |(b, _)| b);
    let tokens: Vec<Token> = tokenize(d, sql)
        .into_iter()
        .filter(|t| !t.is_trivia())
        .collect();
    tokens
        .iter()
        .find(|t| t.end > at)
        .or(tokens.last())
        .map(|t| t.start..t.end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use TokenKind::*;
    use rt_core::{Product, ServerInfo, Version};

    #[test]
    fn error_tokens() {
        let d = dialect(Product::Postgres);
        let cases: &[(&str, u32, Option<&str>)] = &[
            ("SELECT * FORM k", 10, Some("FORM")),
            // Inside a token: all of it.
            ("SELECT * FORM k", 12, Some("FORM")),
            // Characters, not bytes.
            ("SELECT 'é' FORM k", 12, Some("FORM")),
            // Whitespace or a comment: the next token.
            ("SELECT 1 /* c */ FORM", 10, Some("FORM")),
            // Past the end: the last token.
            ("SELECT 1 +  ", 13, Some("+")),
            ("SELECT 1 +", 99, Some("+")),
            ("  ", 1, None),
            ("SELECT", 0, None),
        ];
        for (sql, position, want) in cases {
            let got = error_token(&d, sql, *position).map(|r| &sql[r]);
            assert_eq!(got, *want, "{sql:?} at {position}");
        }
    }

    pub(crate) fn dialect(product: Product) -> Dialect {
        Dialect::for_server(&ServerInfo {
            product,
            version: Version::new(16, 0, 0),
        })
        .unwrap()
    }

    fn kinds(product: Product, sql: &str) -> Vec<(TokenKind, &str)> {
        tokenize(&dialect(product), sql)
            .into_iter()
            .filter(|t| t.kind != Whitespace)
            .map(|t| (t.kind, t.text(sql)))
            .collect()
    }

    #[test]
    fn postgres() {
        let p = Product::Postgres;
        assert_eq!(
            kinds(
                p,
                "SELECT $1, E'it\\'s;', 'a''b', $$x;$$, $fn$ $$ ; $fn$ /* a /* b */ ; */ \"q\"\"i\""
            ),
            [
                (Word, "SELECT"),
                (Parameter, "$1"),
                (Punct, ","),
                (String, "E'it\\'s;'"),
                (Punct, ","),
                (String, "'a''b'"),
                (Punct, ","),
                (String, "$$x;$$"),
                (Punct, ","),
                (String, "$fn$ $$ ; $fn$"),
                (BlockComment, "/* a /* b */ ; */"),
                (QuotedIdent, "\"q\"\"i\""),
            ]
        );
        // A backslash is plain text in a standard string.
        assert_eq!(
            kinds(p, "'a\\' ; 'b'"),
            [(String, "'a\\'"), (Punct, ";"), (String, "'b'")]
        );
        assert_eq!(
            kinds(p, "1--c\n2"),
            [(Number, "1"), (LineComment, "--c"), (Number, "2")]
        );
        assert_eq!(
            kinds(p, "x::numeric(1.5e-3)"),
            [
                (Word, "x"),
                (Punct, ":"),
                (Punct, ":"),
                (Word, "numeric"),
                (Punct, "("),
                (Number, "1.5e-3"),
                (Punct, ")"),
            ]
        );
    }

    #[test]
    fn mysql() {
        let m = Product::MySql;
        assert_eq!(
            kinds(
                m,
                "SELECT `a``b`, \"s;\\\"\", 'it\\'s' # c;\n1--1 -- c\n/* a /* b */"
            ),
            [
                (Word, "SELECT"),
                (QuotedIdent, "`a``b`"),
                (Punct, ","),
                (String, "\"s;\\\"\""),
                (Punct, ","),
                (String, "'it\\'s'"),
                (LineComment, "# c;"),
                (Number, "1"),
                (Punct, "-"),
                (Punct, "-"),
                (Number, "1"),
                (LineComment, "-- c"),
                (BlockComment, "/* a /* b */"),
            ]
        );
        assert_eq!(
            kinds(m, "/*!40101 SET NAMES utf8 */; /* plain */"),
            [
                (ExecutableComment, "/*!40101 SET NAMES utf8 */"),
                (Punct, ";"),
                (BlockComment, "/* plain */")
            ]
        );
        // MariaDB runs `/*M!NNNNNN … */` too.
        assert_eq!(
            kinds(m, "/*M!100000 SELECT 1 */"),
            [(ExecutableComment, "/*M!100000 SELECT 1 */")]
        );
        // `$` is part of a MySQL identifier, not a quote.
        assert_eq!(
            kinds(m, "a$b $$"),
            [(Word, "a$b"), (Punct, "$"), (Punct, "$")]
        );
    }

    #[test]
    fn sqlite() {
        let s = Product::Sqlite;
        assert_eq!(
            kinds(s, "[a;b] `c` \"d\" x'00' ?"),
            [
                (QuotedIdent, "[a;b]"),
                (QuotedIdent, "`c`"),
                (QuotedIdent, "\"d\""),
                (Word, "x"),
                (String, "'00'"),
                (Parameter, "?"),
            ]
        );
    }

    #[test]
    fn unterminated_runs_to_the_end() {
        for (p, sql) in [
            (Product::Postgres, "SELECT 'abc"),
            (Product::Postgres, "SELECT $$abc"),
            (Product::Postgres, "SELECT /* abc"),
            (Product::MySql, "SELECT 'a\\"),
            (Product::Sqlite, "SELECT [abc"),
        ] {
            let t = tokenize(&dialect(p), sql);
            assert_eq!(t.last().map(|t| t.end), Some(sql.len()), "{sql}");
            assert_eq!(t.len(), 3, "{sql}: {t:?}");
        }
    }

    #[test]
    fn unicode() {
        let sql = "SELECT naïve, 'é;' FROM \"東京\" -- ü\n";
        let t = kinds(Product::Postgres, sql);
        assert_eq!(t[1], (Word, "naïve"));
        assert_eq!(t[3], (String, "'é;'"));
        assert_eq!(t[5], (QuotedIdent, "\"東京\""));
    }
}

#[cfg(test)]
mod fuzz {
    use super::tests::dialect;
    use super::*;
    use proptest::prelude::*;
    use rt_core::Product;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(10_000))]

        /// Any text, in every dialect: tokens are non-empty, contiguous, on
        /// character boundaries, and re-join to the input.
        #[test]
        fn tokens_rejoin_to_the_input(sql in "(?s)[ -~\\n\\t'\"`$#;/*\\\\\\[\\]éü東-]{0,80}") {
            for p in [Product::Postgres, Product::MySql, Product::Sqlite, Product::DuckDb] {
                let tokens = tokenize(&dialect(p), &sql);
                let mut at = 0;
                for t in &tokens {
                    prop_assert_eq!(t.start, at);
                    prop_assert!(t.end > t.start);
                    prop_assert!(sql.is_char_boundary(t.end));
                    at = t.end;
                }
                prop_assert_eq!(at, sql.len());
            }
        }
    }
}
