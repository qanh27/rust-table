use rt_core::{ColumnType, ServerInfo};

use crate::dialect::{DatabaseSwitch, Dialect, Lexical, LiteralStyle, Placeholder, Returning};

pub(crate) fn dialect(server: &ServerInfo) -> Dialect {
    Dialect {
        server: *server,
        ident_quote: '"',
        literals: LiteralStyle::Postgres,
        placeholder: Placeholder::Numbered,
        // INSERT/UPDATE/DELETE … RETURNING since 8.2; we support 14+.
        returning: Returning::ALL,
        database_switch: DatabaseSwitch::Reconnect,
        begin_read_only: Some("START TRANSACTION READ ONLY"),
        read_only_session: Some("SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY"),
        lexical_session: Some("SET standard_conforming_strings = on"),
        explain: "EXPLAIN (FORMAT JSON, VERBOSE)",
        explain_write: "EXPLAIN (FORMAT JSON, VERBOSE)",
        explain_analyze: Some("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, VERBOSE)"),
        analyze_table: "ANALYZE",
        sort_memory: Some("work_mem"),
        bool_text: ["false", "true"],
        binary_as_hex: true,
        update_default: true,
        all_defaults: " DEFAULT VALUES",
        truncate: "TRUNCATE TABLE",
        dump_frame: None,
        last_insert_id: None,
        lexical: Lexical {
            ident_quotes: &[('"', '"')],
            double_quote_strings: false,
            backslash_escapes: false,
            e_strings: true,
            dollar_quotes: true,
            nested_comments: true,
            hash_comments: false,
            dash_comment_needs_space: false,
            delimiter_command: false,
            executable_comments: false,
            backslash_commands: true,
        },
        local_files: false,
        functions_may_write: true,
        type_category: super::type_category,
        text_type: "text",
        ci_like: "ILIKE",
        failed_transaction: Some("25P02"),
        loose_affinity: false,
        write_param,
        compare_param: write_param,
        same_text,
        sequence_catch_up,
        returned,
        catalog: &super::catalog::CATALOG,
        alter: &super::alter::ALTER,
    }
}

/// Text is cast to the column type on the server (binding `&str` to a
/// non-text parameter fails without `::text::<type>`). Binary values are bound
/// as bytes, so they need no cast. `ty.engine_name` must be the catalog's
/// `format_type` spelling (schema-qualified where needed), not the driver's
/// short name, so enum and domain casts resolve.
/// The server's own text for the value (what the text protocol sent), in
/// byte order: json, arrays and citext included.
/// `char(n)` reads back padded to `n`, but its cast to text drops the
/// trailing spaces: the loaded value is compared without them too.
fn same_text(column: &str, ty: &ColumnType, param: &str) -> String {
    let base = crate::engines::base_name(&ty.engine_name);
    if matches!(base.as_str(), "character" | "char" | "bpchar") {
        format!("CAST({column} AS text) COLLATE \"C\" = rtrim({param}, ' ')")
    } else {
        format!("CAST({column} AS text) COLLATE \"C\" = {param}")
    }
}

/// As text: a bound statement's rows come back binary, which the driver
/// can't print for every type (json, arrays…), and the cursor it reads
/// those through can't hold an INSERT. Cast to text, a value reads as the
/// server's own text, as a browse shows it.
fn returned(column: &str) -> String {
    format!("CAST({column} AS text)")
}

/// Text is cast through `text` to the column's type, `bytea` included: the
/// server reads `\x…` (how a loaded `bytea` comes back) as its bytes. Bytes
/// go as they are, bound as `bytea`.
fn write_param(n: usize, ty: &ColumnType, bytes: bool) -> String {
    if bytes || ty.engine_name.trim().is_empty() {
        format!("${n}")
    } else {
        format!("${n}::text::{}", unbounded(&ty.engine_name))
    }
}

/// The type without a length limit. An explicit cast to `varchar(10)`,
/// `char(10)` or `bit(8)` cuts or pads the value without an error; cast to
/// the unbounded type, the column's own assignment refuses a value too long
/// ("value too long for type character varying(10)"), and a filter on
/// `varchar(10)` doesn't match a longer value cut short. Array brackets
/// stay: `character varying(10)[]` → `character varying[]`.
fn unbounded(engine_name: &str) -> String {
    let name = engine_name.trim();
    let Some(open) = name.find('(') else {
        return name.to_string();
    };
    let base = name[..open].trim().to_ascii_lowercase();
    let to = match base.as_str() {
        "character varying" | "varchar" => "character varying",
        "character" | "char" | "bpchar" => "bpchar",
        "bit varying" | "varbit" | "bit" => "bit varying",
        _ => return name.to_string(),
    };
    let rest = name[open..].find(')').map_or("", |c| &name[open + c + 1..]);
    format!("{to}{rest}")
}

/// One statement per serial or identity column of `columns`: the sequence
/// moves up to the table's highest value, never back, and only where the
/// user may move it (otherwise it is left as it was).
/// The privilege checks sit in a `CASE`, which Postgres evaluates in order.
fn sequence_catch_up(
    d: &Dialect,
    table: &rt_core::TableRef,
    columns: &[rt_core::Column],
) -> Vec<String> {
    use crate::quote::{quote_ident, quote_literal, quote_table};
    let name = quote_table(d, table);
    columns
        .iter()
        .filter(|c| {
            c.identity.is_some()
                || c.default
                    .as_deref()
                    .is_some_and(|x| x.starts_with("nextval("))
        })
        .map(|c| {
            let column = quote_ident(d, &c.name);
            format!(
                "SELECT pg_catalog.setval(s, m) FROM \
                 (SELECT pg_catalog.pg_get_serial_sequence({}, {}) AS s, max({column}) AS m \
                 FROM {name}) AS x \
                 WHERE CASE WHEN pg_catalog.has_sequence_privilege(s, 'UPDATE') \
                 AND pg_catalog.has_sequence_privilege(s, 'SELECT') \
                 THEN m > COALESCE(pg_catalog.pg_sequence_last_value(s::regclass), 0) \
                 ELSE false END",
                quote_literal(d, &name),
                quote_literal(d, &c.name),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::unbounded;

    #[test]
    fn length_limits_are_left_to_the_column() {
        for (from, to) in [
            ("character varying(10)", "character varying"),
            ("varchar(10)", "character varying"),
            ("character(3)", "bpchar"),
            ("bit(8)", "bit varying"),
            ("bit varying(8)", "bit varying"),
            ("character varying(10)[]", "character varying[]"),
            ("numeric(12,2)", "numeric(12,2)"),
            (
                "timestamp(3) without time zone",
                "timestamp(3) without time zone",
            ),
            ("public.\"Mood\"", "public.\"Mood\""),
            ("integer", "integer"),
        ] {
            assert_eq!(unbounded(from), to, "{from}");
        }
    }
}
