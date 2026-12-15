//! Format SQL (M2-14; `DESIGN.md`, SQL editor → Format and EXPLAIN): each
//! statement through `sqlformat`, kept only when our tokenizer reads the
//! same tokens after it (whitespace aside; comments, strings, quoted names
//! and executable comments included). Anything else stays as written (`02-tech-stack.md`, SQL
//! formatting): a formatter that changed meaning would be worse than none.

use sqlformat::{FormatOptions, Indent, QueryParams};

use crate::Dialect;
use crate::split::split;
use crate::tokens::{TokenKind, tokenize};

/// `sql` with each statement formatted where that is provably safe. The
/// text between statements (delimiters, `DELIMITER` lines, comments before
/// a statement) is kept as it is.
pub fn format(d: &Dialect, sql: &str) -> String {
    let mut out = String::with_capacity(sql.len() + sql.len() / 4);
    let mut at = 0;
    for s in split(d, sql) {
        out.push_str(&sql[at..s.sql.start]);
        out.push_str(&statement(d, &sql[s.sql.clone()]));
        at = s.sql.end;
    }
    out.push_str(&sql[at..]);
    out
}

/// One statement, formatted, or as it was when formatting isn't safe.
fn statement(d: &Dialect, sql: &str) -> String {
    let once = run(d, sql);
    if same_tokens(d, sql, &once) {
        once
    } else {
        sql.to_string()
    }
}

fn run(d: &Dialect, sql: &str) -> String {
    let options = FormatOptions {
        indent: Indent::Spaces(2),
        // Keywords keep the case they were typed in.
        uppercase: None,
        lines_between_queries: 1,
        // Postgres's own syntax (`::`, arrays, `$1`) where its rules apply.
        dialect: if d.lexical.dollar_quotes {
            sqlformat::Dialect::PostgreSql
        } else {
            sqlformat::Dialect::Generic
        },
        ..FormatOptions::default()
    };
    sqlformat::format(sql, &QueryParams::None, &options)
        .trim()
        .to_string()
}

/// The same tokens, in order, whitespace aside.
fn same_tokens(d: &Dialect, a: &str, b: &str) -> bool {
    let significant = |s: &str| -> Vec<(TokenKind, String)> {
        tokenize(d, s)
            .into_iter()
            .filter(|t| t.kind != TokenKind::Whitespace)
            .map(|t| (t.kind, t.text(s).to_string()))
            .collect()
    };
    significant(a) == significant(b)
}

#[cfg(test)]
mod tests {
    use rt_core::{Product, ServerInfo, Version};

    use super::*;

    fn d(product: Product) -> Dialect {
        Dialect::for_server(&ServerInfo {
            product,
            version: Version::new(16, 0, 0),
        })
    }

    /// The fixtures: each engine's awkward cases. Formatting keeps every
    /// token, and formatting the result again changes nothing.
    fn fixtures() -> Vec<(Product, &'static str)> {
        vec![
            (
                Product::Postgres,
                "select id,name from users where id in (select user_id from orders where total>100) order by name",
            ),
            (
                Product::Postgres,
                "CREATE FUNCTION f() RETURNS int AS $body$\nBEGIN\n  RETURN  1;   -- kept\nEND;\n$body$ LANGUAGE plpgsql;\nselect f()",
            ),
            (
                Product::Postgres,
                "select a::text, b[1], E'it''s\\n' from t where c = $1",
            ),
            (
                Product::Postgres,
                "/* a /* nested */ comment */ select 1; -- the end",
            ),
            (
                Product::MySql,
                "select `order`.`id`, \"text\" from `order` where `group` = 'a\\'b' # hash comment\n",
            ),
            (
                Product::MySql,
                "DELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END$$\nDELIMITER ;\nselect 3",
            ),
            (Product::MySql, "/*!40101 SET NAMES utf8mb4 */; select   1"),
            (
                Product::Sqlite,
                "create trigger tr after insert on t begin update t set n=n+1; end; select * from t",
            ),
            (
                Product::Sqlite,
                "select [weird name], \"x\" from t limit 10 offset 5",
            ),
        ]
    }

    #[test]
    fn formatting_keeps_every_token_and_is_stable() {
        for (product, sql) in fixtures() {
            let d = d(product);
            let once = format(&d, sql);
            assert!(same_tokens(&d, sql, &once), "{product:?}: {sql}\n=> {once}");
            assert_eq!(format(&d, &once), once, "{product:?}: a re-run changes it");
            assert_eq!(
                split(&d, &once).len(),
                split(&d, sql).len(),
                "{product:?}: statements"
            );
        }
    }

    #[test]
    fn formats_a_plain_select() {
        let once = format(
            &d(Product::Postgres),
            "select id,name from users where id>1 order by name",
        );
        assert_ne!(once, "select id,name from users where id>1 order by name");
        assert!(once.contains('\n'), "{once}");
        assert!(once.starts_with("select"), "case kept: {once}");
    }

    /// Bodies sqlformat can't be trusted with stay exactly as written.
    #[test]
    fn dollar_quoted_bodies_and_delimiter_scripts_unchanged() {
        let pg = d(Product::Postgres);
        let body = "$body$\nBEGIN\n  RETURN  1;   -- kept\nEND;\n$body$";
        let f = format(
            &pg,
            &format!("CREATE FUNCTION f() RETURNS int AS {body} LANGUAGE plpgsql"),
        );
        assert!(f.contains(body), "{f}");
        let my = d(Product::MySql);
        let script =
            "DELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END$$\nDELIMITER ;\n";
        let f = format(&my, &format!("{script}select 3"));
        assert!(f.starts_with("DELIMITER $$\n"), "{f}");
        assert!(f.contains("\nDELIMITER ;\n"), "{f}");
        assert!(f.contains("`order`") || !f.contains("order"));
    }

    #[test]
    fn text_between_statements_is_kept() {
        let my = d(Product::MySql);
        let f = format(&my, "select 1;\n\n-- next\nselect   2;");
        assert!(
            f.starts_with("select\n  1;\n\n-- next\nselect\n  2;"),
            "{f:?}"
        );
    }
}
