use rt_core::{ColumnType, ServerInfo};

use crate::dialect::{DatabaseSwitch, Dialect, Lexical, LiteralStyle, Placeholder, Returning};

pub(crate) fn dialect(server: &ServerInfo) -> Dialect {
    Dialect {
        server: *server,
        ident_quote: '"',
        literals: LiteralStyle::Standard,
        placeholder: Placeholder::Question,
        // RETURNING since 3.35; the bundled library is 3.54.1, and it is the
        // library, not the file, that decides.
        returning: Returning::ALL,
        database_switch: DatabaseSwitch::Attached,
        // No read-only transactions: safe mode Read-only opens the file with
        // SQLITE_OPEN_READONLY.
        begin_read_only: None,
        read_only_session: None,
        lexical_session: None,
        // Plain EXPLAIN lists the VDBE program; the plan is QUERY PLAN.
        explain: "EXPLAIN QUERY PLAN",
        explain_write: "EXPLAIN QUERY PLAN",
        explain_analyze: None,
        analyze_table: "ANALYZE",
        sort_memory: None,
        bool_text: ["0", "1"],
        binary_as_hex: false,
        update_default: false,
        all_defaults: " DEFAULT VALUES",
        truncate: "DELETE FROM",
        dump_frame: None,
        last_insert_id: Some("last_insert_rowid()"),
        // SQLite also accepts MySQL and SQL Server identifier quotes.
        lexical: Lexical {
            ident_quotes: &[('"', '"'), ('`', '`'), ('[', ']')],
            double_quote_strings: false,
            backslash_escapes: false,
            e_strings: false,
            dollar_quotes: false,
            nested_comments: false,
            hash_comments: false,
            dash_comment_needs_space: false,
            delimiter_command: false,
            executable_comments: false,
            backslash_commands: false,
        },
        local_files: false,
        functions_may_write: false,
        type_category: super::type_category,
        // LIKE ignores ASCII case.
        text_type: "TEXT",
        ci_like: "LIKE",
        failed_transaction: None,
        loose_affinity: true,
        write_param,
        compare_param: write_param,
        same_text,
        sequence_catch_up: |_, _, _| Vec::new(),
        returned: |column| column.to_string(),
        catalog: &super::catalog::CATALOG,
        alter: &super::alter::ALTER,
    }
}

/// Column affinity converts bound text where the column is numeric.
/// A declared `COLLATE NOCASE` would otherwise apply.
fn same_text(column: &str, _ty: &ColumnType, param: &str) -> String {
    format!("CAST({column} AS TEXT) = {param} COLLATE BINARY")
}

fn write_param(_n: usize, _ty: &ColumnType, _bytes: bool) -> String {
    "?".to_string()
}
