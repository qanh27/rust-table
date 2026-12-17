//! What a statement does: the only classifier. The safety gate,
//! result handling, transaction tracking, the schema cache and the raw WHERE
//! filter all ask it.
//!
//! Anything not provably read-only is not `Read`: a CTE holding a write,
//! `SELECT … FOR UPDATE` or `INTO`, a call to a function that isn't known to
//! be safe where functions can write, `EXPLAIN ANALYZE` of a write (it runs
//! it), `SET`, `PRAGMA` with a value. A statement it doesn't recognise is
//! `Unknown`, which every consumer treats as a write.

use rt_core::ReadOnlyReason;

use crate::dialect::Dialect;
use crate::tokens::{TokenKind, tokenize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementKind {
    /// Changes nothing: its rows go to the result grid.
    Read,
    /// Changes data or session state.
    Write,
    /// Changes the schema (or privileges): the schema cache is read again.
    Ddl,
    /// Opens or ends a transaction or savepoint.
    Transaction,
    /// Not recognised; treated as `Write`.
    Unknown,
}

impl StatementKind {
    /// Only `Read` is known to change nothing.
    pub fn is_read(self) -> bool {
        self == Self::Read
    }
}

/// The kind of one statement (as `split` gives it; a trailing `;` is fine).
pub fn classify(d: &Dialect, sql: &str) -> StatementKind {
    statement(d, &significant(d, sql))
}

/// The kind of text that may hold several statements (a driver runs them
/// all): the strictest of its statements' kinds. Schema over data over
/// transaction control over reads; one statement is as `classify` says.
pub fn classify_script(d: &Dialect, sql: &str) -> StatementKind {
    use StatementKind::*;
    let parts = crate::split::split(d, sql);
    if parts.len() <= 1 {
        return classify(d, sql);
    }
    let rank = |k: StatementKind| match k {
        Read => 0,
        Transaction => 1,
        Write | Unknown => 2,
        Ddl => 3,
    };
    parts
        .into_iter()
        .map(|p| classify(d, &sql[p.sql]))
        .max_by_key(|k| rank(*k))
        .unwrap_or(Read)
}

/// ⌘⌥E: `sql` behind the dialect's EXPLAIN, which shows its plan
/// without running it; a statement that already is an EXPLAIN is left as
/// it is (an ANALYZE in it then goes through the safety gate as typed).
pub fn explain_statement(d: &Dialect, sql: &str) -> String {
    if is_explain(d, sql) {
        sql.to_string()
    } else if classify(d, sql).is_read() {
        format!("{} {sql}", d.explain)
    } else {
        format!("{} {sql}", d.explain_write)
    }
}

/// The statement ⌘⌥E put the dialect's EXPLAIN before; `None` for any
/// other text, an EXPLAIN typed in another form included.
pub fn explained_statement<'a>(d: &Dialect, sql: &'a str) -> Option<&'a str> {
    [d.explain, d.explain_write]
        .into_iter()
        .find_map(|prefix| sql.strip_prefix(prefix)?.strip_prefix(' '))
}

/// The plan of a read with each step timed: `sql` behind the dialect's
/// EXPLAIN ANALYZE, which runs it. `None` for anything but a read, and
/// where the engine has none.
pub fn analyze_statement(d: &Dialect, sql: &str) -> Option<String> {
    let prefix = d.explain_analyze?;
    (!is_explain(d, sql) && classify(d, sql).is_read()).then(|| format!("{prefix} {sql}"))
}

/// Whether `sql` shows a plan by running its statement: `EXPLAIN
/// ANALYZE …`, MariaDB's `ANALYZE SELECT …`.
pub fn explain_runs(d: &Dialect, sql: &str) -> bool {
    let toks = significant(d, sql);
    let Some(first) = toks.first() else {
        return false;
    };
    let after = &toks[1..];
    if first.is_any(&["EXPLAIN", "DESCRIBE", "DESC"]) {
        matches!(explained(after), (true, rest) if !rest.is_empty())
    } else if first.is_any(ANALYZE) {
        analyzed(after).is_some()
    } else {
        false
    }
}

/// Whether `sql` is `EXPLAIN` (or `DESCRIBE`) of something: the safety gate
/// confirms one that runs a write even where writes run unasked.
pub fn is_explain(d: &Dialect, sql: &str) -> bool {
    significant(d, sql)
        .first()
        .is_some_and(|t| t.is_any(&["EXPLAIN", "DESCRIBE", "DESC"]))
}

/// Whether `sql` (one statement or a script) reaches outside the database
/// where SQL can (`Dialect::local_files`): writes a file (`COPY … TO`,
/// `EXPORT DATABASE`), installs or loads an extension, or changes what
/// SQL may reach (`SET enable_external_access`, …). The safety gate asks
/// about these in every safe mode.
pub fn reaches_outside(d: &Dialect, sql: &str) -> bool {
    if !d.local_files {
        return false;
    }
    crate::split::split(d, sql)
        .into_iter()
        .any(|p| outside(&significant(d, &sql[p.sql])))
}

fn outside(toks: &[Tok]) -> bool {
    let Some(first) = toks.first() else {
        return false;
    };
    let setting = |at: usize| {
        toks.get(at).is_some_and(|t| {
            crate::engines::duckdb::ACCESS_SETTINGS
                .iter()
                .any(|s| t.text.eq_ignore_ascii_case(s))
        })
    };
    match first.text.to_ascii_uppercase().as_str() {
        "COPY" => {
            let mut depth = 0usize;
            toks.iter().any(|t| {
                if t.punct("(") {
                    depth += 1;
                } else if t.punct(")") {
                    depth = depth.saturating_sub(1);
                }
                depth == 0 && t.is("TO")
            })
        }
        "EXPORT" | "INSTALL" | "LOAD" | "FORCE" => true,
        "UPDATE" => toks.get(1).is_some_and(|t| t.is("EXTENSIONS")),
        "SET" | "RESET" => {
            let at = if toks
                .get(1)
                .is_some_and(|t| t.is_any(&["GLOBAL", "SESSION", "LOCAL"]))
            {
                2
            } else {
                1
            };
            setting(at)
        }
        "PRAGMA" => setting(1),
        _ => false,
    }
}

/// The one relation a query reads, if its text shows its result
/// rows are that relation's rows; its name, unquoted.
///
/// Conservative, because origins alone can mislead: SQLite reports a view's
/// columns, and a `UNION`'s, as those of a base table, and a self-join's
/// columns all name one table though they come from different rows. So a
/// set operation, a `JOIN`, a CTE, a derived table (`FROM (…)`), a function
/// or a list of relations makes the result read-only. Subqueries elsewhere
/// (`WHERE id IN (SELECT …)`) don't change which row a result row is.
/// The caller then checks the name is the table the columns come from;
/// if not, a view or a CTE stands between.
pub fn single_relation(d: &Dialect, sql: &str) -> Result<Relation, ReadOnlyReason> {
    let toks = significant(d, sql);
    // Outside parentheses (`(SELECT …) UNION (SELECT …)` included): a
    // subquery in a condition doesn't change which row a result row is.
    let mut depth = 0i32;
    let mut outer = Vec::new();
    for t in &toks {
        if t.punct("(") {
            depth += 1;
        } else if t.punct(")") {
            depth -= 1;
        } else if depth == 0 {
            outer.push(*t);
        }
    }
    if outer
        .iter()
        .any(|t| t.is_any(&["UNION", "INTERSECT", "EXCEPT"]))
    {
        return Err(ReadOnlyReason::SetOperation);
    }
    if outer.iter().any(|t| t.is("JOIN")) {
        return Err(ReadOnlyReason::Join);
    }
    if outer.first().is_some_and(|t| t.is("WITH")) {
        return Err(ReadOnlyReason::Derived);
    }
    // The first FROM outside parentheses.
    let mut depth = 0i32;
    let mut from = None;
    for (i, t) in toks.iter().enumerate() {
        if t.punct("(") {
            depth += 1;
        } else if t.punct(")") {
            depth -= 1;
        } else if depth == 0 && t.is("FROM") {
            from = Some(i);
            break;
        }
    }
    let rest = &toks[from.ok_or(ReadOnlyReason::Expression)? + 1..];
    // `schema.name`, `db.name` or `name`, each part quoted or not.
    let mut name = None;
    let mut parts = 0;
    for t in rest {
        let expects_name = parts % 2 == 0;
        match t.kind {
            TokenKind::Word | TokenKind::QuotedIdent if expects_name => {
                name = Some(*t);
                parts += 1;
            }
            TokenKind::Punct if !expects_name && t.text == "." => parts += 1,
            _ => break,
        }
    }
    // `FROM (SELECT …)`.
    let name = name.ok_or(ReadOnlyReason::Derived)?;
    // What follows the relation up to the next clause: an alias, but no
    // second relation.
    let after = &rest[parts..];
    let end = after
        .iter()
        .position(|t| {
            t.punct(";")
                || t.is_any(&[
                    "WHERE", "GROUP", "HAVING", "WINDOW", "ORDER", "LIMIT", "OFFSET", "FETCH",
                    "FOR", "LOCK",
                ])
        })
        .unwrap_or(after.len());
    // A function's rows (`generate_series(…)`).
    if after.first().is_some_and(|t| t.punct("(")) {
        return Err(ReadOnlyReason::Expression);
    }
    if after[..end].iter().any(|t| t.punct(",") || t.punct("(")) {
        return Err(ReadOnlyReason::Join);
    }
    Ok(match name.kind {
        TokenKind::QuotedIdent => Relation {
            name: crate::quote::unquote_ident(name.text),
            quoted: true,
        },
        _ => Relation {
            name: name.text.to_string(),
            quoted: false,
        },
    })
}

/// The relation [`single_relation`] found, as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relation {
    pub name: String,
    /// Quoted names match exactly; plain ones ignoring ASCII case (each
    /// engine folds or compares them so, in its default settings).
    pub quoted: bool,
}

impl Relation {
    pub fn names(&self, table: &str) -> bool {
        if self.quoted {
            self.name == table
        } else {
            self.name.eq_ignore_ascii_case(table)
        }
    }
}

/// A token that isn't whitespace or a comment.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tok<'a> {
    pub(crate) kind: TokenKind,
    pub(crate) text: &'a str,
}

impl Tok<'_> {
    fn is(&self, word: &str) -> bool {
        self.kind == TokenKind::Word && self.text.eq_ignore_ascii_case(word)
    }

    fn is_any(&self, words: &[&str]) -> bool {
        words.iter().any(|w| self.is(w))
    }

    fn punct(&self, p: &str) -> bool {
        self.kind == TokenKind::Punct && self.text == p
    }
}

/// The statement's tokens without trivia. A MySQL `/*!NNNNN … */` is run by
/// the server, so its contents count.
pub(crate) fn significant<'a>(d: &Dialect, sql: &'a str) -> Vec<Tok<'a>> {
    let mut out = Vec::new();
    for t in tokenize(d, sql) {
        if t.is_trivia() {
            continue;
        }
        let text = t.text(sql);
        if t.kind == TokenKind::ExecutableComment {
            let body = text
                .strip_prefix("/*M!")
                .or_else(|| text.strip_prefix("/*!"))
                .unwrap_or(text);
            let body = body.strip_suffix("*/").unwrap_or(body);
            out.extend(significant(
                d,
                body.trim_start_matches(|c: char| c.is_ascii_digit()),
            ));
        } else {
            out.push(Tok { kind: t.kind, text });
        }
    }
    out
}

/// BEGIN or START TRANSACTION: a write when it asks for READ WRITE.
fn opens(toks: &[Tok]) -> StatementKind {
    if toks.windows(2).any(|w| w[0].is("READ") && w[1].is("WRITE")) {
        StatementKind::Write
    } else {
        StatementKind::Transaction
    }
}

fn statement(d: &Dialect, toks: &[Tok]) -> StatementKind {
    use StatementKind::*;
    // `(SELECT …) UNION (SELECT …)`.
    let toks = &toks[toks.iter().take_while(|t| t.punct("(")).count()..];
    let Some(first) = toks.first().filter(|t| t.kind == TokenKind::Word) else {
        return Unknown;
    };
    let second = toks.get(1);
    match first.text.to_ascii_uppercase().as_str() {
        "SELECT" | "WITH" | "VALUES" | "TABLE" => query(d, toks),
        // `FETCH` reads a cursor; declaring one over a write isn't a read.
        "SHOW" | "USE" | "FETCH" => Read,
        "EXPLAIN" | "DESCRIBE" | "DESC" => explain(d, &toks[1..]),
        // MariaDB's `ANALYZE [FORMAT=JSON] SELECT …` runs the statement and
        // shows its plan; without one, `ANALYZE t` reads statistics.
        "ANALYZE" | "ANALYSE" => match analyzed(&toks[1..]) {
            Some(rest) => statement(d, rest),
            None => Write,
        },
        "PRAGMA" => pragma(&toks[1..]),
        // A transaction opened READ WRITE overrides a read-only session
        // (Read-only's second layer), so it counts as a write.
        "START" if second.is_some_and(|t| t.is("TRANSACTION")) => opens(toks),
        // MariaDB's `BEGIN NOT ATOMIC … END` runs a compound statement.
        "BEGIN" if second.is_some_and(|t| t.is("NOT")) => Unknown,
        "BEGIN" => opens(toks),
        // Ends another session's prepared transaction: its writes commit
        // (or are thrown away) here.
        "COMMIT" | "ROLLBACK" if toks.iter().any(|t| t.is("PREPARED")) => Write,
        "COMMIT" | "END" | "ROLLBACK" | "ABORT" | "SAVEPOINT" | "RELEASE" => Transaction,
        // SQLite's ATTACH and DETACH change which schemas there are.
        "CREATE" | "ALTER" | "DROP" | "RENAME" | "COMMENT" | "GRANT" | "REVOKE" | "ATTACH"
        | "DETACH" => Ddl,
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "REPLACE" | "UPSERT" | "TRUNCATE" | "COPY"
        | "CALL" | "DO" | "SET" | "RESET" | "LOAD" | "VACUUM" | "REINDEX" | "CLUSTER"
        | "REFRESH" | "LOCK" | "UNLOCK" | "PREPARE" | "EXECUTE" | "DEALLOCATE" | "NOTIFY"
        | "LISTEN" | "UNLISTEN" | "OPTIMIZE" | "REPAIR" | "FLUSH" | "KILL" | "HANDLER"
        | "CHECKPOINT" | "DISCARD" | "IMPORT" | "INSTALL" | "UNINSTALL" | "START" => Write,
        _ => Unknown,
    }
}

/// `SELECT`, `WITH`, `VALUES`, `TABLE`: a read unless something in it writes.
fn query(d: &Dialect, toks: &[Tok]) -> StatementKind {
    // Inside `WITH name (cols) AS (…), …` before the main query: a name
    // followed by `(` there is a column list, not a call.
    let mut header = toks.first().is_some_and(|t| t.is("WITH"));
    let mut depth = 0usize;
    for (i, t) in toks.iter().enumerate() {
        let next = toks.get(i + 1);
        match t.kind {
            TokenKind::Punct if t.text == "(" => depth += 1,
            TokenKind::Punct if t.text == ")" => depth = depth.saturating_sub(1),
            // MySQL `@v := …` sets a variable.
            TokenKind::Punct if t.text == ":" && next.is_some_and(|n| n.punct("=")) => {
                return StatementKind::Write;
            }
            // Postgres's `SELECT … INTO name` (`TEMP`, `UNLOGGED`, `TABLE`)
            // makes a table: schema, as `CREATE TABLE AS`, so the sidebar
            // reads it. MySQL's `INTO @v`, `OUTFILE` and
            // `DUMPFILE` make none: a write, below.
            TokenKind::Word
                if t.is("INTO")
                    && depth == 0
                    && !next.is_some_and(|n| {
                        n.is_any(&["OUTFILE", "DUMPFILE"]) || n.text.starts_with('@')
                    }) =>
            {
                return StatementKind::Ddl;
            }
            TokenKind::Word => {
                // A write in a CTE, `SELECT … INTO`, row locks.
                if t.is_any(&["INSERT", "UPDATE", "DELETE", "MERGE", "INTO"])
                    || (t.is("REPLACE") && next.is_some_and(|n| n.is("INTO")))
                    || (t.is("FOR") && next.is_some_and(|n| n.is_any(&["SHARE", "KEY", "NO"])))
                    || (t.is("LOCK") && next.is_some_and(|n| n.is("IN")))
                {
                    return StatementKind::Write;
                }
                if header && depth == 0 && t.is_any(&["SELECT", "VALUES", "TABLE"]) {
                    header = false;
                }
                if next.is_some_and(|n| n.punct("("))
                    && !(header && depth == 0)
                    && may_write_call(d, toks, i)
                {
                    return StatementKind::Write;
                }
            }
            // `"archive"(1)`, `` `bump`(1) ``: a quoted name is never a
            // keyword or a known built-in, so a call to it may write.
            TokenKind::QuotedIdent
                if d.functions_may_write
                    && next.is_some_and(|n| n.punct("("))
                    && !(header && depth == 0)
                    && !is_type_position(toks, i) =>
            {
                return StatementKind::Write;
            }
            _ => {}
        }
    }
    StatementKind::Read
}

/// `toks[i]` is a word followed by `(`: is it a call to a function that may
/// write?
fn may_write_call(d: &Dialect, toks: &[Tok], i: usize) -> bool {
    if !d.functions_may_write {
        return false;
    }
    let name = toks[i].text.to_ascii_lowercase();
    if NOT_CALLS.contains(&name.as_str()) || keyword_in_place(toks, i, &name) {
        return false;
    }
    if is_type_position(toks, i) {
        return false;
    }
    let prev = i.checked_sub(1).map(|p| toks[p]);
    let safe = SAFE_FUNCTIONS.contains(&name.as_str());
    if prev.is_some_and(|p| p.punct(".")) {
        // Qualified: only the built-in schema's own functions are known.
        let schema = i.checked_sub(2).map(|p| toks[p]);
        return !(safe && schema.is_some_and(|s| s.is("pg_catalog")));
    }
    !safe
}

/// A type: `::numeric(10,2)`, `CAST(x AS varchar(10))`.
fn is_type_position(toks: &[Tok], i: usize) -> bool {
    let at = |back: usize| i.checked_sub(back).map(|p| toks[p]);
    // Both colons of `::`: one alone is an array slice's `[1:f(x)]`, where
    // a call runs.
    let cast = at(1).is_some_and(|t| t.punct(":")) && at(2).is_some_and(|t| t.punct(":"));
    cast || at(1).is_some_and(|t| t.is("AS"))
}

/// Words that are keywords only where the grammar puts them; anywhere else
/// (Postgres doesn't reserve them) they may name a user function.
fn keyword_in_place(toks: &[Tok], i: usize, name: &str) -> bool {
    let prev = i.checked_sub(1).map(|p| toks[p]);
    let after_paren = prev.is_some_and(|p| p.punct(")"));
    match name {
        // `count(*) FILTER (WHERE …)`, `sum(a) OVER (…)`, `MATCH (a) AGAINST (…)`.
        "filter" | "over" | "against" => after_paren,
        "match" => toks[i..].iter().any(|t| t.is("AGAINST")),
        // MySQL `USE INDEX (i)`, `FORCE INDEX (i)`, `IGNORE INDEX (i)`.
        "index" => prev.is_some_and(|p| p.is_any(&["USE", "FORCE", "IGNORE"])),
        // `WITH x AS MATERIALIZED (…)`, `AS NOT MATERIALIZED (…)`.
        "materialized" => prev.is_some_and(|p| p.is_any(&["AS", "NOT"])),
        // `character varying(10)`, `bit varying(8)`.
        "varying" => prev.is_some_and(|p| p.is_any(&["CHARACTER", "CHAR", "BIT", "NATIONAL"])),
        // MySQL `FROM t PARTITION (p0)`: after the table's name.
        "partition" => prev.is_some_and(|p| {
            p.kind == TokenKind::QuotedIdent
                || (p.kind == TokenKind::Word && !p.is_any(&["SELECT", "DISTINCT", "ALL"]))
        }),
        // `GROUP BY ROLLUP (a)`, `CUBE (a)`, `GROUPING SETS (…)`.
        "rollup" | "cube" | "sets" => toks[..i]
            .iter()
            .rev()
            .find(|t| t.is_any(CLAUSES))
            .is_some_and(|t| t.is("GROUP")),
        _ => false,
    }
}

/// Words that start a clause of a query, for [`keyword_in_place`].
const CLAUSES: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "GROUP",
    "HAVING",
    "WINDOW",
    "ORDER",
    "LIMIT",
    "RETURNING",
];

/// Postgres takes an option's name quoted too: `EXPLAIN ("analyze") …`.
fn quoted_analyze(t: &Tok) -> bool {
    t.kind == TokenKind::QuotedIdent
        && t.text.len() >= 2
        && ANALYZE
            .iter()
            .any(|w| t.text[1..t.text.len() - 1].eq_ignore_ascii_case(w))
}

/// `EXPLAIN` (and MySQL's `DESCRIBE`) runs the statement only with ANALYZE.
fn explain(d: &Dialect, toks: &[Tok]) -> StatementKind {
    match explained(toks) {
        (_, []) => StatementKind::Read,
        (true, rest) => statement(d, rest),
        _ => StatementKind::Read,
    }
}

/// The statement MariaDB's `ANALYZE [FORMAT=JSON] <statement>` runs; `None`
/// for `ANALYZE t` and MySQL's `ANALYZE [NO_WRITE_TO_BINLOG | LOCAL]
/// TABLE t`, which read statistics.
fn analyzed<'a, 's>(toks: &'a [Tok<'s>]) -> Option<&'a [Tok<'s>]> {
    if toks
        .first()
        .is_some_and(|t| t.is_any(&["TABLE", "NO_WRITE_TO_BINLOG", "LOCAL"]))
    {
        return None;
    }
    Some(explained(toks).1).filter(|rest| !rest.is_empty())
}

/// What follows `EXPLAIN`: whether it says ANALYZE, and the statement it
/// explains (empty when there is none, as in `EXPLAIN t`).
fn explained<'a, 's>(toks: &'a [Tok<'s>]) -> (bool, &'a [Tok<'s>]) {
    let mut analyze = false;
    let mut i = 0;
    // Postgres `(ANALYZE, BUFFERS)`, `(ANALYZE false)`.
    if toks.first().is_some_and(|t| t.punct("("))
        && toks.get(1).is_some_and(|t| !t.is_any(STATEMENTS))
    {
        let mut depth = 0;
        while let Some(t) = toks.get(i) {
            i += 1;
            if t.punct("(") {
                depth += 1;
            } else if t.punct(")") {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            } else if t.is_any(ANALYZE) || quoted_analyze(t) {
                let off = toks
                    .get(i)
                    .is_some_and(|v| v.is_any(&["false", "off"]) || v.text == "0");
                analyze = analyze || !off;
            }
        }
    }
    // `ANALYZE VERBOSE`, `QUERY PLAN`, `FORMAT = JSON`, then the statement.
    while let Some(t) = toks.get(i) {
        if t.is_any(STATEMENTS) {
            break;
        }
        analyze = analyze || t.is_any(ANALYZE);
        i += 1;
    }
    (analyze, &toks[i.min(toks.len())..])
}

/// SQLite: a pragma that reports is a read; one given a value, or one that
/// acts (`optimize`, `wal_checkpoint`), is a write.
fn pragma(toks: &[Tok]) -> StatementKind {
    // `PRAGMA main.table_info(t)`.
    let at = if toks.get(1).is_some_and(|t| t.punct(".")) {
        2
    } else {
        0
    };
    let Some(name) = toks.get(at).filter(|t| t.kind == TokenKind::Word) else {
        return StatementKind::Unknown;
    };
    let name = name.text.to_ascii_lowercase();
    let after = toks.get(at + 1).filter(|t| !t.punct(";"));
    let read = QUERY_PRAGMAS.contains(&name.as_str())
        || (after.is_none() && STATUS_PRAGMAS.contains(&name.as_str()));
    if read {
        StatementKind::Read
    } else {
        StatementKind::Write
    }
}

/// Postgres takes the British spelling too.
const ANALYZE: &[&str] = &["ANALYZE", "ANALYSE"];

/// Words that start a statement `EXPLAIN` can be given.
const STATEMENTS: &[&str] = &[
    "SELECT", "WITH", "VALUES", "TABLE", "INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE",
    "CREATE", "EXECUTE", "DECLARE",
];

/// Keywords followed by `(` that aren't calls.
const NOT_CALLS: &[&str] = &[
    "all",
    "and",
    "any",
    "array",
    "as",
    "between",
    "by",
    "case",
    "distinct",
    "else",
    "except",
    "exists",
    "from",
    "grouping",
    "having",
    "in",
    "intersect",
    "interval",
    "is",
    "join",
    "lateral",
    "like",
    "ilike",
    "limit",
    "not",
    "offset",
    "on",
    "or",
    "returning",
    "row",
    "select",
    "some",
    "table",
    "then",
    "union",
    "using",
    "values",
    "when",
    "where",
    "window",
    "with",
    "within",
];

/// Built-in functions that only compute: a `SELECT` calling them is a read.
/// Anything else may be a user function that writes (Postgres, MySQL).
/// Built-in functions that only read; also what autocomplete offers.
pub(crate) const BUILTIN_FUNCTIONS: &[&str] = SAFE_FUNCTIONS;

const SAFE_FUNCTIONS: &[&str] = &[
    // Aggregates and windows.
    "count",
    "sum",
    "avg",
    "min",
    "max",
    "array_agg",
    "string_agg",
    "json_agg",
    "jsonb_agg",
    "json_object_agg",
    "jsonb_object_agg",
    "bool_and",
    "bool_or",
    "every",
    "bit_and",
    "bit_or",
    "bit_xor",
    "group_concat",
    "json_arrayagg",
    "json_objectagg",
    "stddev",
    "stddev_pop",
    "stddev_samp",
    "variance",
    "var_pop",
    "var_samp",
    "percentile_cont",
    "percentile_disc",
    "mode",
    "rank",
    "dense_rank",
    "row_number",
    "ntile",
    "lag",
    "lead",
    "first_value",
    "last_value",
    "nth_value",
    "cume_dist",
    "percent_rank",
    // Conditionals and casts.
    "coalesce",
    "nullif",
    "greatest",
    "least",
    "ifnull",
    "isnull",
    "if",
    "iif",
    "cast",
    "convert",
    "char",
    "varchar",
    "decimal",
    "numeric",
    "binary",
    "signed",
    "unsigned",
    // Text.
    "lower",
    "upper",
    "lcase",
    "ucase",
    "initcap",
    "length",
    "char_length",
    "character_length",
    "octet_length",
    "bit_length",
    "substr",
    "substring",
    "mid",
    "left",
    "right",
    "trim",
    "ltrim",
    "rtrim",
    "btrim",
    "lpad",
    "rpad",
    "replace",
    "reverse",
    "repeat",
    "space",
    "concat",
    "concat_ws",
    "position",
    "strpos",
    "instr",
    "locate",
    "split_part",
    "format",
    "quote_ident",
    "quote_literal",
    "quote_nullable",
    "md5",
    "sha1",
    "sha2",
    "encode",
    "decode",
    "to_hex",
    "hex",
    "unhex",
    "ascii",
    "chr",
    "regexp_replace",
    "regexp_match",
    "regexp_matches",
    "regexp_like",
    "regexp_substr",
    "regexp_instr",
    "regexp_split_to_array",
    "translate",
    "overlay",
    "starts_with",
    "field",
    "find_in_set",
    "elt",
    "soundex",
    "string_to_array",
    "array_to_string",
    // Numbers.
    "abs",
    "ceil",
    "ceiling",
    "floor",
    "round",
    "trunc",
    "truncate",
    "mod",
    "power",
    "pow",
    "sqrt",
    "exp",
    "ln",
    "log",
    "log10",
    "log2",
    "sign",
    "pi",
    "random",
    "rand",
    "degrees",
    "radians",
    "sin",
    "cos",
    "tan",
    "asin",
    "acos",
    "atan",
    "atan2",
    "cot",
    "div",
    "width_bucket",
    // Dates and times.
    "now",
    "current_date",
    "current_time",
    "current_timestamp",
    "localtime",
    "localtimestamp",
    "clock_timestamp",
    "statement_timestamp",
    "transaction_timestamp",
    "date_trunc",
    "date_part",
    "extract",
    "age",
    "make_date",
    "make_time",
    "make_timestamp",
    "make_timestamptz",
    "make_interval",
    "to_char",
    "to_date",
    "to_timestamp",
    "to_number",
    "date",
    "time",
    "timestamp",
    "datetime",
    "date_format",
    "date_add",
    "date_sub",
    "datediff",
    "timestampdiff",
    "timestampadd",
    "from_unixtime",
    "unix_timestamp",
    "str_to_date",
    "curdate",
    "curtime",
    "sysdate",
    "year",
    "month",
    "day",
    "dayofweek",
    "dayofmonth",
    "dayofyear",
    "hour",
    "minute",
    "second",
    "week",
    "weekday",
    "last_day",
    "timediff",
    "utc_timestamp",
    "justify_days",
    "justify_hours",
    "justify_interval",
    "timezone",
    // JSON (functions that return a changed copy don't write).
    "json_extract",
    "json_object",
    "json_array",
    "json_build_object",
    "json_build_array",
    "jsonb_build_object",
    "jsonb_build_array",
    "to_json",
    "to_jsonb",
    "row_to_json",
    "json_typeof",
    "jsonb_typeof",
    "json_array_length",
    "jsonb_array_length",
    "jsonb_pretty",
    "json_each",
    "jsonb_each",
    "json_each_text",
    "jsonb_each_text",
    "json_array_elements",
    "jsonb_array_elements",
    "json_array_elements_text",
    "jsonb_array_elements_text",
    "jsonb_set",
    "jsonb_insert",
    "jsonb_path_query",
    "jsonb_path_exists",
    "json_unquote",
    "json_contains",
    "json_keys",
    "json_length",
    "json_valid",
    "json_quote",
    "json_set",
    "json_insert",
    "json_replace",
    "json_remove",
    "json_table",
    // Arrays and sets.
    "generate_series",
    "unnest",
    "array_length",
    "array_position",
    "array_remove",
    "array_append",
    "array_prepend",
    "array_cat",
    "cardinality",
    "array_upper",
    "array_lower",
    // The session and the catalog.
    "version",
    "current_user",
    "session_user",
    "user",
    "current_database",
    "current_schema",
    "current_schemas",
    "database",
    "schema",
    "pg_typeof",
    "typeof",
    "pg_backend_pid",
    "connection_id",
    "last_insert_id",
    "found_rows",
    "row_count",
    "pg_size_pretty",
    "pg_total_relation_size",
    "pg_relation_size",
    "pg_database_size",
    "pg_table_size",
    "pg_indexes_size",
    "pg_get_viewdef",
    "pg_get_indexdef",
    "pg_get_constraintdef",
    "pg_get_triggerdef",
    "pg_get_functiondef",
    "pg_get_expr",
    "format_type",
    "obj_description",
    "col_description",
    "has_table_privilege",
    "has_schema_privilege",
    "gen_random_uuid",
    "uuid",
];

/// Pragmas that report, with or without an argument.
const QUERY_PRAGMAS: &[&str] = &[
    "table_info",
    "table_xinfo",
    "table_list",
    "index_list",
    "index_info",
    "index_xinfo",
    "foreign_key_list",
    "foreign_key_check",
    "integrity_check",
    "quick_check",
];

/// Pragmas that report a setting when given no value.
const STATUS_PRAGMAS: &[&str] = &[
    "application_id",
    "auto_vacuum",
    "automatic_index",
    "busy_timeout",
    "cache_size",
    "cache_spill",
    "cell_size_check",
    "collation_list",
    "compile_options",
    "data_version",
    "database_list",
    "defer_foreign_keys",
    "encoding",
    "foreign_keys",
    "freelist_count",
    "function_list",
    "journal_mode",
    "journal_size_limit",
    "legacy_alter_table",
    "locking_mode",
    "max_page_count",
    "mmap_size",
    "module_list",
    "page_count",
    "page_size",
    "pragma_list",
    "query_only",
    "recursive_triggers",
    "schema_version",
    "secure_delete",
    "synchronous",
    "temp_store",
    "trusted_schema",
    "user_version",
    "wal_autocheckpoint",
];

#[cfg(test)]
mod tests {
    use rt_core::{Product, ServerInfo, Version};

    use super::StatementKind::*;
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

    /// DuckDB's statements that reach the machine's files or extensions;
    /// the same text elsewhere is gated as any write is.
    #[test]
    fn what_reaches_outside() {
        let duck = d(Product::DuckDb);
        for sql in [
            "COPY t TO 'out.csv'",
            "COPY (SELECT 1) TO 'out.parquet' (FORMAT parquet)",
            "EXPORT DATABASE 'dir'",
            "INSTALL spatial",
            "FORCE INSTALL spatial",
            "LOAD spatial",
            "UPDATE EXTENSIONS",
            "SET enable_external_access = false",
            "SET GLOBAL allowed_directories = ['/tmp']",
            "RESET autoload_known_extensions",
            "PRAGMA enable_external_access",
            "SELECT 1; COPY t TO 'x.csv'",
        ] {
            assert!(reaches_outside(&duck, sql), "{sql}");
        }
        for sql in [
            "COPY t FROM 'in.csv'",
            "SELECT * FROM read_csv('a.csv')",
            "UPDATE t SET a = 1",
            "SET threads = 4",
            "ATTACH 'other.duckdb'",
        ] {
            assert!(!reaches_outside(&duck, sql), "{sql}");
        }
        assert!(!reaches_outside(
            &d(Product::Postgres),
            "COPY t TO '/tmp/x'"
        ));
        assert_eq!(classify(&duck, "EXPORT DATABASE 'dir'"), Unknown);
        assert_eq!(classify(&duck, "INSTALL spatial"), Write);
        assert_eq!(classify(&duck, "SELECT * FROM 'a.parquet'"), Read);
    }

    /// The text shapes whose rows are one relation's rows.
    #[test]
    fn single_relations() {
        use ReadOnlyReason::*;
        let ok = |p: Product, sql: &str, name: &str, quoted: bool| {
            assert_eq!(
                single_relation(&d(p), sql),
                Ok(Relation {
                    name: name.into(),
                    quoted
                }),
                "{sql}"
            );
        };
        for p in ALL.iter().copied() {
            ok(p, "SELECT * FROM t", "t", false);
            ok(
                p,
                "select a from T where a in (select b from u join v on true)",
                "T",
                false,
            );
            ok(
                p,
                "SELECT a FROM s.t AS x WHERE a > 1 ORDER BY a LIMIT 3;",
                "t",
                false,
            );
            ok(p, "SELECT (SELECT 1 FROM u) AS a, b FROM t x", "t", false);
            ok(p, "/* c */ SELECT a -- from u\n FROM t", "t", false);
        }
        ok(
            Product::Postgres,
            "SELECT a FROM \"My \"\"T\"\"\" FOR UPDATE",
            "My \"T\"",
            true,
        );
        ok(Product::MySql, "SELECT a FROM `db`.`t``x`", "t`x", true);
        let no = |sql: &str, why: ReadOnlyReason| {
            assert_eq!(
                single_relation(&d(Product::Postgres), sql),
                Err(why),
                "{sql}"
            );
        };
        no("SELECT a FROM t UNION SELECT a FROM t", SetOperation);
        no("SELECT a FROM t EXCEPT SELECT 1", SetOperation);
        no("(SELECT a FROM t) UNION (SELECT a FROM t)", SetOperation);
        no("SELECT a FROM (SELECT a FROM t UNION SELECT 1) s", Derived);
        no("SELECT a FROM t JOIN t u ON u.a = t.a", Join);
        no("SELECT a FROM t, u", Join);
        no("SELECT a FROM t x, t y WHERE x.a = y.a", Join);
        no("SELECT a FROM (SELECT a FROM t) s", Derived);
        no("WITH s AS (SELECT a FROM t) SELECT a FROM s", Derived);
        no("SELECT a FROM generate_series(1, 3) a", Expression);
        no("SELECT 1", Expression);
        assert!(
            Relation {
                name: "T".into(),
                quoted: false
            }
            .names("t")
        );
        assert!(
            !Relation {
                name: "T".into(),
                quoted: true
            }
            .names("t")
        );
    }

    fn d(product: Product) -> Dialect {
        Dialect::for_server(&ServerInfo {
            product,
            version: Version::new(16, 0, 0),
        })
        .unwrap()
    }

    /// ⌘⌥E's statement shows a plan and never runs the statement,
    /// writes included; one that is already an EXPLAIN is left as typed.
    #[test]
    fn explain_statement_is_a_read_per_engine() {
        let at = |product, major, minor, patch| {
            Dialect::for_server(&ServerInfo {
                product,
                version: Version::new(major, minor, patch),
            })
            .unwrap()
        };
        let json = "EXPLAIN FORMAT=JSON";
        for (dialect, read, write) in [
            (
                at(Product::Postgres, 17, 0, 0),
                "EXPLAIN (FORMAT JSON, VERBOSE)",
                "EXPLAIN (FORMAT JSON, VERBOSE)",
            ),
            (at(Product::MySql, 8, 0, 40), "EXPLAIN FORMAT=TREE", json),
            (at(Product::MySql, 8, 0, 15), json, json),
            (at(Product::MariaDb, 11, 4, 0), json, json),
            (
                at(Product::Sqlite, 3, 46, 0),
                "EXPLAIN QUERY PLAN",
                "EXPLAIN QUERY PLAN",
            ),
        ] {
            for sql in [
                "SELECT * FROM t",
                "DELETE FROM t WHERE id = 1",
                "UPDATE t SET a = 1",
            ] {
                let e = explain_statement(&dialect, sql);
                let prefix = if sql.starts_with("SELECT") {
                    read
                } else {
                    write
                };
                assert_eq!(e, format!("{prefix} {sql}"));
                assert_eq!(classify(&dialect, &e), Read, "{e}");
            }
        }
        let pg = d(Product::Postgres);
        let typed = "EXPLAIN ANALYZE DELETE FROM t";
        assert_eq!(explain_statement(&pg, typed), typed);
        assert_eq!(classify(&pg, typed), Write, "as typed, through the gate");
    }

    /// Analyze runs a read to time it: only a read, only where the engine
    /// has one, and the gate sees it run.
    #[test]
    fn analyze_statement_per_engine() {
        let at = |product, major, minor, patch| {
            Dialect::for_server(&ServerInfo {
                product,
                version: Version::new(major, minor, patch),
            })
            .unwrap()
        };
        let read = "SELECT * FROM t";
        for (dialect, prefix) in [
            (
                at(Product::Postgres, 14, 0, 0),
                Some("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, VERBOSE)"),
            ),
            (at(Product::MySql, 8, 0, 18), Some("EXPLAIN ANALYZE")),
            (at(Product::MySql, 8, 0, 17), None),
            (at(Product::MariaDb, 11, 4, 0), Some("ANALYZE FORMAT=JSON")),
            (at(Product::Sqlite, 3, 46, 0), None),
        ] {
            let a = analyze_statement(&dialect, read);
            assert_eq!(a, prefix.map(|p| format!("{p} {read}")));
            if let Some(a) = a {
                assert!(explain_runs(&dialect, &a), "{a}");
                assert_eq!(classify(&dialect, &a), Read, "{a}");
            }
            let explained = explain_statement(&dialect, read);
            assert!(!explain_runs(&dialect, &explained));
            assert_eq!(explained_statement(&dialect, &explained), Some(read));
            assert_eq!(explained_statement(&dialect, read), None);
            assert_eq!(analyze_statement(&dialect, "DELETE FROM t"), None);
            assert_eq!(analyze_statement(&dialect, "EXPLAIN SELECT 1"), None);
        }
    }

    /// MariaDB's `ANALYZE <statement>` runs it; `ANALYZE t` and
    /// `ANALYZE TABLE t` read statistics, a write.
    #[test]
    fn analyze_runs_its_statement() {
        let maria = d(Product::MariaDb);
        let pg = d(Product::Postgres);
        assert_eq!(classify(&maria, "ANALYZE FORMAT=JSON SELECT 1"), Read);
        assert_eq!(classify(&maria, "ANALYZE DELETE FROM t"), Write);
        assert!(explain_runs(&maria, "ANALYZE DELETE FROM t"));
        assert_eq!(classify(&maria, "ANALYZE TABLE t"), Write);
        assert_eq!(classify(&maria, "ANALYZE LOCAL TABLE t"), Write);
        assert!(!explain_runs(&maria, "ANALYZE TABLE t"));
        assert_eq!(classify(&pg, "ANALYZE VERBOSE orders"), Write);
        assert!(!explain_runs(&pg, "ANALYZE orders"));
        assert!(explain_runs(&pg, "EXPLAIN (ANALYZE) SELECT 1"));
        assert!(!explain_runs(&pg, "EXPLAIN (ANALYZE false) SELECT 1"));
        assert!(!explain_runs(&pg, "EXPLAIN SELECT 1"));
    }

    /// A script is as strict as its strictest statement (a driver
    /// runs every statement in the text it is given).
    #[test]
    fn scripts() {
        let pg = d(Product::Postgres);
        for (sql, kind) in [
            ("BEGIN; DELETE FROM orders; COMMIT", Write),
            ("SHOW search_path; DELETE FROM t", Write),
            ("SELECT 1; SELECT 2", Read),
            ("BEGIN; SELECT 1; COMMIT", Transaction),
            ("DELETE FROM t; DROP TABLE t", Ddl),
            ("SELECT 1;", Read),
            ("DELETE FROM t", Write),
        ] {
            assert_eq!(classify_script(&pg, sql), kind, "{sql}");
        }
    }

    /// (products, statement, kind): one table for every consumer.
    const CASES: &[(&[Product], &str, StatementKind)] = &[
        // Reads.
        (ALL, "SELECT 1", Read),
        (ALL, "select * from t where a = 1;", Read),
        (ALL, "  -- note\n/* c */ SELECT 1", Read),
        (ALL, "(SELECT 1) UNION (SELECT 2)", Read),
        (
            ALL,
            "SELECT count(*), max(a), coalesce(b, 'x') FROM t GROUP BY c",
            Read,
        ),
        (
            ALL,
            "SELECT lower(name) AS n, sum(total) OVER (PARTITION BY c) FROM t",
            Read,
        ),
        (
            ALL,
            "SELECT a FROM t WHERE b IN (1, 2) AND EXISTS (SELECT 1 FROM u)",
            Read,
        ),
        (ALL, "SELECT CAST(a AS decimal(10, 2)) FROM t", Read),
        (ALL, "WITH x AS (SELECT 1 AS a) SELECT a FROM x", Read),
        (
            ALL,
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 5) SELECT x FROM n",
            Read,
        ),
        (ALL, "VALUES (1, 'a'), (2, 'b')", Read),
        (ALL, "SELECT 'INSERT INTO t' AS s, \"update\" FROM t", Read),
        (ALL, "EXPLAIN SELECT * FROM t", Read),
        (ALL, "EXPLAIN DELETE FROM t", Read),
        (
            PG,
            "SELECT a::numeric(10,2), now(), pg_catalog.lower(b) FROM t",
            Read,
        ),
        (PG, "SELECT * FROM generate_series(1, 10) g", Read),
        (
            PG,
            "SELECT a::bit(3), CAST(b AS bpchar(3)), CAST(c AS character varying(10)) FROM t",
            Read,
        ),
        (PG, "TABLE t", Read),
        (PG, "SHOW search_path", Read),
        (PG, "EXPLAIN (ANALYZE false, COSTS) DELETE FROM t", Read),
        (PG, "EXPLAIN (ANALYZE) SELECT 1", Read),
        (PG, "EXPLAIN ANALYZE VERBOSE SELECT * FROM t", Read),
        (PG, "SELECT substring(a FROM 1 FOR 2) FROM t", Read),
        (MY, "SHOW TABLES", Read),
        (MY, "DESCRIBE t", Read),
        (MY, "DESC t", Read),
        (MY, "EXPLAIN FORMAT=JSON SELECT 1", Read),
        (MY, "EXPLAIN ANALYZE SELECT * FROM t", Read),
        (MY, "USE app", Read),
        (
            MY,
            "SELECT ifnull(a, 0), date_format(b, '%Y') FROM `t`",
            Read,
        ),
        (MY, "/*!40101 SELECT 1 */", Read),
        (LITE, "SELECT my_function(a) FROM t", Read),
        (LITE, "EXPLAIN QUERY PLAN SELECT * FROM t", Read),
        (LITE, "PRAGMA table_info(t)", Read),
        (LITE, "PRAGMA main.index_list('t')", Read),
        (LITE, "PRAGMA foreign_keys", Read),
        (LITE, "PRAGMA foreign_keys;", Read),
        (LITE, "PRAGMA integrity_check", Read),
        // Writes inside reads.
        (
            PG,
            "WITH gone AS (DELETE FROM t WHERE a = 1 RETURNING *) SELECT * FROM gone",
            Write,
        ),
        (
            PG,
            "WITH x AS (UPDATE t SET a = 1 RETURNING a) SELECT 1",
            Write,
        ),
        (ALL, "SELECT * FROM t FOR UPDATE", Write),
        (PG, "SELECT * FROM t FOR SHARE", Write),
        (PG, "SELECT * FROM t FOR NO KEY UPDATE", Write),
        (PG, "SELECT * FROM t FOR KEY SHARE", Write),
        (MY, "SELECT * FROM t LOCK IN SHARE MODE", Write),
        (PG, "SELECT * INTO copy FROM t", Ddl),
        (PG, "SELECT * INTO TEMP copy FROM t", Ddl),
        (PG, "WITH x AS (SELECT 1) SELECT * INTO copy FROM x", Ddl),
        (MY, "SELECT a INTO DUMPFILE '/tmp/x' FROM t", Write),
        // `REPLACE INTO` writes rows; it isn't `SELECT … INTO`.
        (
            LITE,
            "WITH x AS (SELECT 1) REPLACE INTO t SELECT * FROM x",
            Write,
        ),
        (ALL, "SELECT replace(a, 'x', 'y') FROM t", Read),
        (MY, "SELECT a INTO OUTFILE '/tmp/x' FROM t", Write),
        (MY, "SELECT a INTO @v FROM t", Write),
        (MY, "SELECT @n := @n + 1 FROM t", Write),
        (PG, "SELECT nextval('s')", Write),
        (
            PG,
            "SELECT set_config('default_transaction_read_only', 'off', false)",
            Write,
        ),
        (PG, "SELECT archive_orders(30)", Write),
        (PG, "SELECT * FROM my_report()", Write),
        (PG, "SELECT public.lower(a) FROM t", Write),
        (PG, "VALUES (nextval('s'))", Write),
        (MY, "SELECT bump_counter(1)", Write),
        (MY, "/*!40101 SELECT bump_counter(1) */", Write),
        (PG, "EXPLAIN ANALYZE DELETE FROM t", Write),
        (PG, "EXPLAIN (ANALYZE, BUFFERS) UPDATE t SET a = 1", Write),
        // A quoted option name, and a call in a slice.
        (PG, "EXPLAIN (\"analyze\") DELETE FROM t", Write),
        (PG, "EXPLAIN (\"analyze\" false) DELETE FROM t", Read),
        (PG, "SELECT (ARRAY[1,2,3])[1:archive_orders(30)]", Write),
        (PG, "SELECT a[1:2], b::numeric(10,2) FROM t", Read),
        (PG, "EXPLAIN (ANALYZE true) SELECT nextval('s')", Write),
        (MY, "EXPLAIN ANALYZE SELECT bump_counter(1)", Write),
        (PG, "EXPLAIN ANALYZE CREATE TABLE x AS SELECT 1", Ddl),
        // Quoted names, British spelling, MariaDB's
        // `/*M!`, keywords Postgres doesn't reserve.
        (PG, "SELECT \"archive_orders\"(30)", Write),
        (PG, "SELECT public.\"archive_orders\"(30)", Write),
        (MY, "SELECT `bump_counter`(1)", Write),
        (PG, "EXPLAIN ANALYSE DELETE FROM t", Write),
        (PG, "EXPLAIN (ANALYSE) DELETE FROM t", Write),
        (MY, "SELECT 1 /*M!100000 , bump_counter(1) */", Write),
        (PG, "SELECT match(1)", Write),
        (PG, "SELECT filter(1)", Write),
        (PG, "SELECT range(1)", Write),
        (PG, "SELECT a FROM t GROUP BY a, cube(a)", Read),
        (PG, "SELECT cube(1)", Write),
        (PG, "SELECT count(*) FILTER (WHERE a > 1) FROM t", Read),
        (PG, "SELECT sum(a) OVER (PARTITION BY b) FROM t", Read),
        (PG, "SELECT a FROM t GROUP BY ROLLUP (a, b)", Read),
        (
            PG,
            "SELECT a FROM t GROUP BY GROUPING SETS ((a), (b))",
            Read,
        ),
        (
            PG,
            "WITH x AS MATERIALIZED (SELECT 1) SELECT * FROM x",
            Read,
        ),
        (PG, "SELECT CAST(a AS character varying(10)) FROM t", Read),
        (MY, "SELECT * FROM t FORCE INDEX (i) WHERE a = 1", Read),
        (MY, "SELECT * FROM t PARTITION (p0)", Read),
        (MY, "SELECT * FROM t WHERE MATCH (a) AGAINST ('x')", Read),
        (PG, "SELECT CAST(a AS \"varchar\"(10)) FROM t", Read),
        // Writes.
        (ALL, "INSERT INTO t (a) VALUES (1)", Write),
        (ALL, "UPDATE t SET a = 1 WHERE id = 2", Write),
        (ALL, "DELETE FROM t", Write),
        (ALL, "REPLACE INTO t (a) VALUES (1)", Write),
        (
            PG,
            "MERGE INTO t USING u ON t.id = u.id WHEN MATCHED THEN DELETE",
            Write,
        ),
        (PG, "TRUNCATE t", Write),
        (PG, "COPY t FROM '/tmp/x.csv'", Write),
        (PG, "COPY t TO STDOUT", Write),
        (PG, "CALL archive(1)", Write),
        (PG, "DO $$ BEGIN DELETE FROM t; END $$", Write),
        (PG, "SET search_path = app", Write),
        (PG, "SET TRANSACTION READ WRITE", Write),
        (PG, "RESET ALL", Write),
        (PG, "VACUUM t", Write),
        (PG, "ANALYZE t", Write),
        (PG, "REFRESH MATERIALIZED VIEW v", Write),
        (PG, "LOCK TABLE t IN ACCESS EXCLUSIVE MODE", Write),
        (PG, "NOTIFY ch", Write),
        (PG, "PREPARE q AS DELETE FROM t", Write),
        (PG, "EXECUTE q", Write),
        (MY, "SET @a = 1", Write),
        (MY, "LOAD DATA INFILE '/tmp/x' INTO TABLE t", Write),
        (MY, "OPTIMIZE TABLE t", Write),
        (MY, "/*!40101 SET NAMES utf8mb4 */", Write),
        (MY, "START REPLICA", Write),
        (LITE, "PRAGMA foreign_keys = ON", Write),
        (LITE, "PRAGMA user_version = 3", Write),
        (LITE, "PRAGMA cache_size(100)", Write),
        (LITE, "PRAGMA optimize", Write),
        (LITE, "PRAGMA wal_checkpoint(TRUNCATE)", Write),
        (LITE, "VACUUM", Write),
        // Schema.
        (ALL, "CREATE TABLE t (id int PRIMARY KEY)", Ddl),
        (ALL, "ALTER TABLE t ADD COLUMN b text", Ddl),
        (ALL, "DROP TABLE t", Ddl),
        (ALL, "CREATE INDEX i ON t (a)", Ddl),
        (PG, "COMMENT ON TABLE t IS 'x'", Ddl),
        (PG, "GRANT SELECT ON t TO app", Ddl),
        (MY, "RENAME TABLE a TO b", Ddl),
        (LITE, "ATTACH DATABASE 'x.db' AS x", Ddl),
        (LITE, "DETACH x", Ddl),
        (PG, "FETCH ALL FROM c", Read),
        (
            LITE,
            "CREATE TRIGGER tr AFTER UPDATE ON t BEGIN UPDATE t SET a = 1; END",
            Ddl,
        ),
        // Transactions.
        (ALL, "BEGIN", Transaction),
        (ALL, "COMMIT", Transaction),
        (ALL, "ROLLBACK", Transaction),
        (ALL, "SAVEPOINT s", Transaction),
        (ALL, "RELEASE SAVEPOINT s", Transaction),
        (ALL, "ROLLBACK TO SAVEPOINT s", Transaction),
        (PG, "START TRANSACTION READ ONLY", Transaction),
        (MY, "START TRANSACTION", Transaction),
        (PG, "END", Transaction),
        (PG, "ABORT", Transaction),
        (LITE, "BEGIN IMMEDIATE", Transaction),
        // What a read-only session must not run.
        (PG, "BEGIN READ WRITE", Write),
        (PG, "begin isolation level serializable, read write", Write),
        (ALL, "START TRANSACTION READ WRITE", Write),
        (
            MY,
            "START TRANSACTION WITH CONSISTENT SNAPSHOT, READ WRITE",
            Write,
        ),
        (PG, "BEGIN READ ONLY", Transaction),
        (PG, "COMMIT PREPARED 'gid'", Write),
        (PG, "ROLLBACK PREPARED 'gid'", Write),
        (MY, "BEGIN NOT ATOMIC DELETE FROM users; END", Unknown),
        // Not recognised.
        (ALL, "", Unknown),
        (ALL, "-- only a comment", Unknown),
        (ALL, "frobnicate the table", Unknown),
        (ALL, "'just a string'", Unknown),
        (LITE, "PRAGMA", Unknown),
    ];

    #[test]
    fn every_case_on_every_dialect_it_names() {
        let mut wrong = Vec::new();
        for (products, sql, want) in CASES {
            for p in *products {
                let got = classify(&d(*p), sql);
                if got != *want {
                    wrong.push(format!("{p:?}: {sql:?} is {got:?}, want {want:?}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn explains() {
        let pg = d(Product::Postgres);
        assert!(is_explain(&pg, "/* x */ explain analyze delete from t"));
        assert!(is_explain(&d(Product::MySql), "DESC SELECT 1"));
        assert!(!is_explain(&pg, "SELECT 'EXPLAIN'"));
        assert!(!is_explain(&pg, ""));
    }

    #[test]
    fn only_read_is_read() {
        assert!(Read.is_read());
        for k in [Write, Ddl, Transaction, Unknown] {
            assert!(!k.is_read());
        }
    }
}
