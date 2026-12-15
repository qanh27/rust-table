//! Statement boundaries, from tokens: a `;` (or the MySQL `DELIMITER`) in a
//! string, comment, quoted name or dollar quote never ends a statement, nor
//! does one inside the `BEGIN … END` body of a trigger, function, procedure
//! or event.

use std::ops::Range;

use crate::dialect::Dialect;
use crate::tokens::{Token, TokenKind, tokenize};

/// One statement in a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementSpan {
    /// The statement, without leading and trailing whitespace and comments
    /// and without its delimiter: the text to run.
    pub sql: Range<usize>,
    /// The statement with the whitespace and comments before it and its
    /// delimiter. Chunks, blank ones included, cover the script end to end.
    pub chunk: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chunk {
    pub span: StatementSpan,
    /// Something to run: not blank, not a client command (`DELIMITER`, psql `\x`).
    pub runnable: bool,
}

/// The statements to run, in order.
pub fn split(d: &Dialect, sql: &str) -> Vec<StatementSpan> {
    chunks(d, sql)
        .into_iter()
        .filter(|c| c.runnable)
        .map(|c| c.span)
        .collect()
}

/// The statement to run for a cursor at byte offset `cursor`: the one the
/// cursor is in (its delimiter included), else the one before it, else the
/// first one after it.
pub fn statement_at(d: &Dialect, sql: &str, cursor: usize) -> Option<StatementSpan> {
    let statements = split(d, sql);
    let inside = statements
        .iter()
        .find(|s| s.sql.start <= cursor && cursor <= s.chunk.end);
    let before = || statements.iter().rev().find(|s| s.chunk.end <= cursor);
    let after = || statements.iter().find(|s| s.sql.start >= cursor);
    inside.or_else(before).or_else(after).cloned()
}

pub(crate) fn chunks(d: &Dialect, sql: &str) -> Vec<Chunk> {
    let tokens = tokenize(d, sql);
    let mut out = Vec::new();
    let mut delimiter = String::from(";");
    let mut chunk_start = 0;
    let mut i = 0;
    'statements: loop {
        let mut first: Option<usize> = None;
        let mut last_end = 0;
        let mut block = Block::default();
        while let Some(t) = tokens.get(i) {
            if t.is_trivia() {
                i += 1;
                continue;
            }
            let delimiter_command = d.lexical.delimiter_command && is_word(t, sql, "DELIMITER");
            let backslash_command = d.lexical.backslash_commands && t.text(sql) == "\\";
            if first.is_none() && (delimiter_command || backslash_command) {
                let line_end = sql[t.end..].find('\n').map_or(sql.len(), |n| t.end + n);
                if delimiter_command
                    && let Some(new) = sql[t.end..line_end].split_whitespace().next()
                {
                    delimiter = new.to_string();
                }
                out.push(Chunk {
                    span: StatementSpan {
                        sql: t.start..sql[..line_end].trim_end().len(),
                        chunk: chunk_start..line_end,
                    },
                    runnable: false,
                });
                chunk_start = line_end;
                i = next_token_at(&tokens, i, line_end);
                continue 'statements;
            }
            // Where the delimiter starts: at this token, or inside a word-like
            // token (MySQL `END$$`: `$` is an identifier character there).
            let found = if sql[t.start..].starts_with(delimiter.as_str()) {
                Some(t.start)
            } else if matches!(
                t.kind,
                TokenKind::Word | TokenKind::Number | TokenKind::Punct
            ) {
                t.text(sql).find(delimiter.as_str()).map(|k| t.start + k)
            } else {
                None
            };
            let own_end = found.unwrap_or(t.end);
            if own_end > t.start {
                first.get_or_insert(t.start);
                block.see(t.kind, &sql[t.start..own_end], &tokens[i + 1..], sql);
                last_end = own_end;
            }
            if let Some(at) = found.filter(|_| block.depth == 0) {
                let end = at + delimiter.len();
                out.push(Chunk {
                    span: StatementSpan {
                        sql: first.unwrap_or(at)..first.map_or(at, |_| last_end),
                        chunk: chunk_start..end,
                    },
                    runnable: first.is_some(),
                });
                chunk_start = end;
                i = next_token_at(&tokens, i, end);
                continue 'statements;
            }
            if found.is_some() {
                // Inside a routine body the delimiter is text: take the whole token.
                last_end = t.end;
            }
            i += 1;
        }
        if chunk_start < sql.len() || out.is_empty() {
            out.push(Chunk {
                span: StatementSpan {
                    sql: first.unwrap_or(sql.len())..first.map_or(sql.len(), |_| last_end),
                    chunk: chunk_start..sql.len(),
                },
                runnable: first.is_some(),
            });
        }
        return out;
    }
}

/// The first token that starts at or after byte `at`.
fn next_token_at(tokens: &[Token], from: usize, at: usize) -> usize {
    tokens[from..]
        .iter()
        .position(|t| t.start >= at)
        .map_or(tokens.len(), |n| from + n)
}

fn is_word(t: &Token, sql: &str, word: &str) -> bool {
    t.kind == TokenKind::Word && t.text(sql).eq_ignore_ascii_case(word)
}

/// `BEGIN … END` nesting in a statement that defines a routine: `CREATE`
/// followed, within its first words, by TRIGGER, FUNCTION, PROCEDURE or
/// EVENT. `CASE … END` nests too; `END IF`, `END LOOP`, `END WHILE` and
/// `END REPEAT` close blocks that never counted.
#[derive(Default)]
struct Block {
    words: usize,
    create: bool,
    routine: bool,
    depth: usize,
    /// The last word was `END`: a `CASE` now is `END CASE`'s, which
    /// closed its block, not a new one (review 2026-12-08).
    ended: bool,
    /// `CREATE [OR REPLACE] RULE`: a `;` inside its parenthesised actions
    /// is the actions' own (2026-12-09).
    rule: bool,
}

impl Block {
    /// `word` is the token's text, cut short where a delimiter starts inside
    /// it; `rest` the tokens after it.
    fn see(&mut self, kind: TokenKind, word: &str, rest: &[Token], sql: &str) {
        // The header ends at the first `(`: `CREATE TABLE log (event text,
        // begin int)` names columns, not a routine.
        if kind == TokenKind::Punct && self.rule {
            match word {
                "(" => self.depth += 1,
                ")" => self.depth = self.depth.saturating_sub(1),
                _ => {}
            }
            return;
        }
        if kind == TokenKind::Punct && word == "(" && !self.routine {
            self.create = false;
        }
        if kind != TokenKind::Word {
            return;
        }
        self.words += 1;
        let w = word;
        if self.words == 1 {
            self.create = w.eq_ignore_ascii_case("CREATE");
        }
        if self.create && !self.routine && self.words <= 4 && w.eq_ignore_ascii_case("RULE") {
            self.rule = true;
            return;
        }
        // MariaDB's compound statement, maybe labelled: `[label:] BEGIN NOT
        // ATOMIC … END` nests as a routine's body; a bare `BEGIN` is a
        // transaction's (2026-12-09).
        if self.words <= 2 && !self.routine && w.eq_ignore_ascii_case("BEGIN") {
            let mut next = rest.iter().filter(|t| !t.is_trivia());
            self.routine = next.next().is_some_and(|t| is_word(t, sql, "NOT"))
                && next.next().is_some_and(|t| is_word(t, sql, "ATOMIC"));
        }
        if self.create && !self.routine && self.words <= 8 {
            self.routine = ["TRIGGER", "FUNCTION", "PROCEDURE", "EVENT"]
                .iter()
                .any(|r| w.eq_ignore_ascii_case(r));
        }
        if !self.routine {
            return;
        }
        let ended = std::mem::take(&mut self.ended);
        if ended && w.eq_ignore_ascii_case("CASE") {
            return;
        }
        if w.eq_ignore_ascii_case("BEGIN") || w.eq_ignore_ascii_case("CASE") {
            self.depth += 1;
        } else if w.eq_ignore_ascii_case("END") && self.depth > 0 {
            let next = rest.iter().find(|t| !t.is_trivia());
            let closes_other = next.is_some_and(|n| {
                ["IF", "LOOP", "WHILE", "REPEAT"]
                    .iter()
                    .any(|k| is_word(n, sql, k))
            });
            if !closes_other {
                self.depth -= 1;
            }
            self.ended = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rt_core::{Product, ServerInfo, Version};

    pub(crate) fn dialect(product: Product) -> Dialect {
        Dialect::for_server(&ServerInfo {
            product,
            version: Version::new(16, 0, 0),
        })
    }

    pub(crate) fn texts(product: Product, sql: &str) -> Vec<&str> {
        split(&dialect(product), sql)
            .into_iter()
            .map(|s| &sql[s.sql])
            .collect()
    }

    #[test]
    fn basics() {
        let p = Product::Postgres;
        assert_eq!(texts(p, "SELECT 1; SELECT 2;"), ["SELECT 1", "SELECT 2"]);
        assert_eq!(
            texts(p, "SELECT 1;\n  SELECT 2  "),
            ["SELECT 1", "SELECT 2"]
        );
        assert_eq!(
            texts(p, ";; ;\n-- only a comment\n/* and */ ;"),
            Vec::<&str>::new()
        );
        assert_eq!(texts(p, ""), Vec::<&str>::new());
        assert_eq!(
            texts(
                p,
                "-- lead\nSELECT 1 /* mid; */ + 1 -- tail;\n; SELECT ';', \";\", $x$;$x$"
            ),
            ["SELECT 1 /* mid; */ + 1", "SELECT ';', \";\", $x$;$x$"]
        );
    }

    #[test]
    fn postgres_routines() {
        let p = Product::Postgres;
        let body = "CREATE FUNCTION f() RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN 1; END $$";
        assert_eq!(
            texts(p, &format!("{body}; SELECT f();")),
            [body, "SELECT f()"]
        );
        let atomic = "CREATE FUNCTION g() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT CASE WHEN true THEN 1 END; SELECT 2; END";
        assert_eq!(
            texts(p, &format!("{atomic};\nBEGIN; COMMIT;")),
            [atomic, "BEGIN", "COMMIT"]
        );
    }

    /// Review 2026-12-08: MySQL's CASE statement ends with `END CASE`,
    /// whose `CASE` opens nothing.
    #[test]
    fn end_case_closes_its_case() {
        let m = Product::MySql;
        let routine = "CREATE PROCEDURE p(x INT) BEGIN CASE x WHEN 1 THEN SELECT 1; \
                       ELSE BEGIN END; END CASE; SELECT CASE WHEN x THEN 2 END; END";
        assert_eq!(
            texts(m, &format!("{routine}; DELETE FROM t; SELECT 3")),
            [routine, "DELETE FROM t", "SELECT 3"]
        );
    }

    #[test]
    fn anonymous_blocks_and_rules() {
        // MariaDB's compound statement outside a routine (2026-12-09).
        let block = "BEGIN NOT ATOMIC DECLARE i INT DEFAULT 0; IF i = 0 THEN SELECT 1; END IF; SELECT 2; END";
        assert_eq!(
            texts(Product::MariaDb, &format!("{block}; SELECT 4")),
            [block, "SELECT 4"]
        );
        let labelled = "outer: BEGIN NOT ATOMIC SELECT 1; END outer";
        assert_eq!(
            texts(Product::MariaDb, &format!("{labelled}; SELECT 4")),
            [labelled, "SELECT 4"]
        );
        // A transaction's BEGIN is still its own statement.
        assert_eq!(
            texts(Product::MariaDb, "BEGIN; SELECT 1; COMMIT"),
            ["BEGIN", "SELECT 1", "COMMIT"]
        );
        // A Postgres rule's actions in parentheses are one statement.
        let rule = "CREATE OR REPLACE RULE r AS ON INSERT TO t DO ALSO (INSERT INTO u VALUES (1); INSERT INTO u VALUES (2))";
        assert_eq!(
            texts(Product::Postgres, &format!("{rule}; SELECT 4")),
            [rule, "SELECT 4"]
        );
        // An unclosed parenthesis elsewhere still ends at `;`.
        assert_eq!(
            texts(Product::Postgres, "SELECT (1; SELECT 2"),
            ["SELECT (1", "SELECT 2"]
        );
    }

    #[test]
    fn sqlite_triggers() {
        let s = Product::Sqlite;
        let trigger = "CREATE TRIGGER t AFTER UPDATE ON k BEGIN UPDATE k SET v = CASE WHEN 1 THEN 'a;' END; DELETE FROM x; END";
        assert_eq!(
            texts(s, &format!("{trigger}; SELECT 1")),
            [trigger, "SELECT 1"]
        );
        // A column called begin in a table doesn't open a block.
        assert_eq!(
            texts(s, "CREATE TABLE b (begin int, [end] int); SELECT 1"),
            ["CREATE TABLE b (begin int, [end] int)", "SELECT 1"]
        );
        // Nor when another column is called event or trigger.
        for p in [s, Product::Postgres, Product::MySql] {
            assert_eq!(
                texts(p, "CREATE TABLE log (event text, begin int); DROP TABLE x"),
                ["CREATE TABLE log (event text, begin int)", "DROP TABLE x"]
            );
        }
    }

    #[test]
    fn mysql_delimiters_and_procedures() {
        let m = Product::MySql;
        let script = "DELIMITER $$\nCREATE PROCEDURE p() BEGIN IF 1 THEN SELECT 1; END IF; SELECT 'x$$'; END$$\nDELIMITER ;\nSELECT 2;";
        assert_eq!(
            texts(m, script),
            [
                "CREATE PROCEDURE p() BEGIN IF 1 THEN SELECT 1; END IF; SELECT 'x$$'; END",
                "SELECT 2"
            ]
        );
        // Without DELIMITER, the body still stays whole.
        let proc_ = "CREATE PROCEDURE q() BEGIN WHILE 0 DO SELECT 1; END WHILE; END";
        assert_eq!(texts(m, &format!("{proc_}; SELECT 3")), [proc_, "SELECT 3"]);
        assert_eq!(
            texts(
                m,
                "/*!40101 SET NAMES utf8mb4 */;\n/* plain */;\nSELECT 1 # c;\n;"
            ),
            ["/*!40101 SET NAMES utf8mb4 */", "SELECT 1"]
        );
        // psql meta-commands are client-side too (pg_dump 17.6+ writes `\restrict`).
        assert_eq!(
            texts(
                Product::Postgres,
                "\\restrict abc\nSELECT 1;\n\\unrestrict abc\n"
            ),
            ["SELECT 1"]
        );
        // DELIMITER is a client command only in MySQL.
        assert_eq!(
            texts(Product::Postgres, "DELIMITER //\nSELECT 1;"),
            ["DELIMITER //\nSELECT 1"]
        );
    }

    #[test]
    fn statement_at_cursor() {
        let d = dialect(Product::Postgres);
        let sql = "SELECT 1;\n\nSELECT 2;  \nSELECT 3";
        let at = |cursor| statement_at(&d, sql, cursor).map(|s| &sql[s.sql]);
        assert_eq!(at(0), Some("SELECT 1"));
        assert_eq!(at(9), Some("SELECT 1"), "right after the ;");
        assert_eq!(at(10), Some("SELECT 1"), "on the blank line after it");
        assert_eq!(at(11), Some("SELECT 2"));
        assert_eq!(at(22), Some("SELECT 2"), "trailing spaces on its line");
        assert_eq!(at(sql.len()), Some("SELECT 3"));
        assert_eq!(
            statement_at(&d, "  \n SELECT 9", 0).map(|s| s.sql),
            Some(4..12)
        );
        assert_eq!(statement_at(&d, "", 0), None);
    }
}

#[cfg(test)]
mod fuzz {
    use super::tests::dialect;
    use super::*;
    use proptest::prelude::*;
    use rt_core::Product;

    /// Pieces that may sit inside a statement in every dialect, each with a
    /// `;` that must not split it.
    const COMMON: &[&str] = &[
        "'a;b'", "'it''s;'", "/* c; */", "-- c;\n", "1.5e3", "x", "(y)",
    ];
    const PG: &[&str] = &[
        "$$x;y$$",
        "$t$ ; $$ $t$",
        "E'q\\';'",
        "\"i;d\"",
        "$1",
        "/* a /* ; */ b */",
    ];
    const MY: &[&str] = &["'b\\';'", "\"s;\\\"\"", "`i;d`", "# c;\n", "/*!40101 x */"];
    const LITE: &[&str] = &["\"i;d\"", "[i;d]", "`i;d`", "x'00'"];
    const SEPARATORS: &[&str] = &[
        ";",
        ";\n",
        ";  ",
        "; -- after;\n",
        ";\n/* gap; */\n",
        ";;\n",
    ];

    fn statement(extra: &'static [&'static str]) -> impl Strategy<Value = String> {
        let atom = prop::sample::select([COMMON, extra].concat());
        (prop::collection::vec(atom, 0..6), prop::bool::ANY).prop_map(|(atoms, routine)| {
            let mut s = String::from("SELECT");
            for a in atoms {
                s.push(' ');
                s.push_str(a);
            }
            // Statements end with a word, never with a comment.
            s.push_str(" z");
            if routine {
                format!("CREATE TRIGGER t BEGIN {s}; CASE WHEN 1 THEN 2 END; END")
            } else {
                s
            }
        })
    }

    fn script(
        product: Product,
        extra: &'static [&'static str],
    ) -> impl Strategy<Value = (Product, Vec<String>, String)> {
        (
            prop::collection::vec(statement(extra), 1..6),
            prop::collection::vec(prop::sample::select(SEPARATORS), 6),
            prop::bool::ANY,
        )
            .prop_map(move |(statements, seps, trailing)| {
                let mut sql = String::from("\n-- lead;\n");
                for (i, s) in statements.iter().enumerate() {
                    sql.push_str(s);
                    if i + 1 < statements.len() || trailing {
                        sql.push_str(seps[i]);
                    }
                }
                (product, statements, sql)
            })
    }

    fn mysql_delimited() -> impl Strategy<Value = (Product, Vec<String>, String)> {
        script(Product::MySql, MY).prop_map(|(p, statements, _)| {
            let mut sql = String::from("DELIMITER $$\n");
            for s in &statements {
                sql.push_str(s);
                sql.push_str("$$\n");
            }
            sql.push_str("DELIMITER ;\nSELECT end_marker;");
            let mut expected = statements;
            expected.push("SELECT end_marker".into());
            (p, expected, sql)
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(10_000))]

        #[test]
        fn split_matches_the_reference(
            (product, expected, sql) in prop_oneof![
                script(Product::Postgres, PG),
                script(Product::MySql, MY),
                script(Product::Sqlite, LITE),
                mysql_delimited(),
            ]
        ) {
            let d = dialect(product);
            let got: Vec<&str> = split(&d, &sql).into_iter().map(|s| &sql[s.sql]).collect();
            prop_assert_eq!(got, expected.iter().map(String::as_str).collect::<Vec<_>>());
            // Chunks re-join to the input.
            let mut at = 0;
            for c in chunks(&d, &sql) {
                prop_assert_eq!(c.span.chunk.start, at);
                prop_assert!(c.span.chunk.start <= c.span.sql.start && c.span.sql.end <= c.span.chunk.end);
                at = c.span.chunk.end;
            }
            prop_assert_eq!(at, sql.len());
        }

        /// Any text at all: chunks still cover it end to end.
        #[test]
        fn chunks_cover_any_text(sql in "(?s)[ -~\\n'\"`$#;/*\\\\éü]{0,60}") {
            for p in [Product::Postgres, Product::MySql, Product::Sqlite] {
                let mut at = 0;
                for c in chunks(&dialect(p), &sql) {
                    prop_assert_eq!(c.span.chunk.start, at);
                    at = c.span.chunk.end;
                }
                prop_assert_eq!(at, sql.len());
            }
        }
    }
}
