use rt_core::{ColumnType, ServerInfo};

use crate::dialect::{DatabaseSwitch, Dialect, Lexical, LiteralStyle, Placeholder, Returning};

pub(crate) fn dialect(server: &ServerInfo) -> Dialect {
    Dialect {
        server: *server,
        ident_quote: '"',
        literals: LiteralStyle::DuckDb,
        placeholder: Placeholder::Numbered,
        returning: Returning::ALL,
        // `USE db` on each session: attached databases share it.
        database_switch: DatabaseSwitch::UseStatement,
        // Safe mode Read-only opens the database read only.
        begin_read_only: None,
        read_only_session: None,
        lexical_session: None,
        explain: "EXPLAIN (FORMAT JSON)",
        explain_write: "EXPLAIN (FORMAT JSON)",
        explain_analyze: Some("EXPLAIN ANALYZE (FORMAT JSON)"),
        analyze_table: "ANALYZE",
        sort_memory: None,
        bool_text: ["false", "true"],
        binary_as_hex: false,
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
            backslash_commands: false,
        },
        // Macros can't write; reading files is the access switch's to allow.
        functions_may_write: false,
        local_files: true,
        type_category: super::type_category,
        text_type: "VARCHAR",
        ci_like: "ILIKE",
        // After an error the transaction is aborted, and COMMIT then rolls
        // it back without one: the driver gives that error this SQLSTATE.
        failed_transaction: Some(FAILED_TRANSACTION),
        loose_affinity: false,
        write_param,
        compare_param: write_param,
        same_text,
        sequence_catch_up: |_, _, _| Vec::new(),
        returned: |column| column.to_string(),
        catalog: &super::catalog::CATALOG,
        alter: &super::alter::ALTER,
    }
}

/// The SQLSTATE the driver gives "Current transaction is aborted" (as
/// Postgres names it).
pub const FAILED_TRANSACTION: &str = "25P02";

/// Bound text is cast to the parameter's type by DuckDB itself.
fn write_param(n: usize, _ty: &ColumnType, _bytes: bool) -> String {
    format!("${n}")
}

/// Floating-point columns compare as numbers: the app's text is the
/// shortest form that reads back as the same value, but DuckDB prints some
/// values with other digits (FLOAT `1353375.25` for `1353375.3`). The rest
/// compare by DuckDB's own text, which the driver writes alike.
fn same_text(column: &str, ty: &ColumnType, param: &str) -> String {
    let base = crate::engines::base_name(&ty.engine_name);
    match base.as_str() {
        "float" | "float4" | "real" => format!("{column} = CAST({param} AS FLOAT)"),
        "double" | "float8" => format!("{column} = CAST({param} AS DOUBLE)"),
        _ => format!("CAST({column} AS VARCHAR) = {param}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_compare_as_numbers() {
        let ty = |n: &str| ColumnType {
            engine_name: n.into(),
            category: super::super::type_category(n),
        };
        assert_eq!(same_text("x", &ty("FLOAT"), "$1"), "x = CAST($1 AS FLOAT)");
        assert_eq!(
            same_text("x", &ty("DOUBLE"), "$1"),
            "x = CAST($1 AS DOUBLE)"
        );
        assert_eq!(
            same_text("x", &ty("INTEGER[]"), "$1"),
            "CAST(x AS VARCHAR) = $1"
        );
    }
}
