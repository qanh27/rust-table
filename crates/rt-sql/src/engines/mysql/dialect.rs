use rt_core::{ColumnType, Product, ServerInfo, TypeCategory, Version};

use crate::dialect::{DatabaseSwitch, Dialect, Lexical, LiteralStyle, Placeholder, Returning};

pub(crate) fn dialect(server: &ServerInfo) -> Dialect {
    Dialect {
        server: *server,
        ident_quote: '`',
        literals: LiteralStyle::MySql,
        placeholder: Placeholder::Question,
        returning: returning(server),
        database_switch: DatabaseSwitch::UseStatement,
        begin_read_only: Some("START TRANSACTION READ ONLY"),
        read_only_session: Some("SET SESSION TRANSACTION READ ONLY"),
        // A combination mode (`ANSI`; MariaDB's `ORACLE`, `MSSQL`, …) reads
        // back as its flags and its own name, and the name sets
        // `ANSI_QUOTES` again: it goes too, its other flags stay.
        lexical_session: Some(
            "SET SESSION sql_mode = TRIM(BOTH ',' FROM \
             REPLACE(REPLACE(REPLACE(REPLACE(REPLACE(REPLACE(REPLACE(REPLACE(\
             CONCAT(',', @@SESSION.sql_mode, ','), \
             ',ANSI_QUOTES,', ','), ',NO_BACKSLASH_ESCAPES,', ','), \
             ',ANSI,', ','), ',DB2,', ','), ',MSSQL,', ','), \
             ',ORACLE,', ','), ',POSTGRESQL,', ','), ',MAXDB,', ','))",
        ),
        // The plan as one text column: TREE from MySQL 8.0.16; before it,
        // and on MariaDB (which has no TREE), JSON.
        explain: if server.product == Product::MySql && server.version >= Version::new(8, 0, 16) {
            "EXPLAIN FORMAT=TREE"
        } else {
            "EXPLAIN FORMAT=JSON"
        },
        explain_write: "EXPLAIN FORMAT=JSON",
        // Its tree text, with times, from MySQL 8.0.18; MariaDB's runs the
        // statement and adds `r_` numbers to its JSON.
        explain_analyze: match server.product {
            Product::MariaDb => Some("ANALYZE FORMAT=JSON"),
            _ if server.version >= Version::new(8, 0, 18) => Some("EXPLAIN ANALYZE"),
            _ => None,
        },
        analyze_table: "ANALYZE TABLE",
        sort_memory: Some("sort_buffer_size"),
        bool_text: ["0", "1"],
        binary_as_hex: false,
        update_default: true,
        all_defaults: " () VALUES ()",
        truncate: "TRUNCATE TABLE",
        dump_frame: Some((
            "/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */;",
            "/*!40101 SET SQL_MODE=@OLD_SQL_MODE */;",
        )),
        last_insert_id: Some("LAST_INSERT_ID()"),
        lexical: Lexical {
            ident_quotes: &[('`', '`')],
            double_quote_strings: true,
            backslash_escapes: true,
            e_strings: false,
            dollar_quotes: false,
            nested_comments: false,
            hash_comments: true,
            dash_comment_needs_space: true,
            delimiter_command: true,
            executable_comments: true,
            backslash_commands: false,
        },
        local_files: false,
        functions_may_write: true,
        type_category: super::type_category,
        // CHAR takes the connection's collation, which is case-insensitive
        // by default (utf8mb4_0900_ai_ci; MariaDB's uca1400_ai_ci).
        text_type: "CHAR",
        ci_like: "LIKE",
        failed_transaction: None,
        loose_affinity: false,
        write_param,
        compare_param,
        same_text,
        sequence_catch_up: |_, _, _| Vec::new(),
        returned: |column| column.to_string(),
        catalog: if server.product == Product::MariaDb {
            &super::catalog::MARIADB
        } else {
            &super::catalog::MYSQL
        },
        alter: &super::alter::ALTER,
    }
}

/// MySQL has no RETURNING (checked on 8.0.40 and 8.4.13). MariaDB has DELETE …
/// RETURNING from 10.0 and INSERT … RETURNING from 10.5, but no UPDATE …
/// RETURNING (checked on 11.4.14; earlier versions from MariaDB's docs).
fn returning(server: &ServerInfo) -> Returning {
    if server.product != Product::MariaDb {
        return Returning::NONE;
    }
    Returning {
        insert: server.version >= Version::new(10, 5, 0),
        update: false,
        delete: server.version >= Version::new(10, 0, 0),
    }
}

/// Byte equality of the UTF-8 text: `utf8mb4_bin` would still pad spaces.
fn same_text(column: &str, _ty: &ColumnType, param: &str) -> String {
    format!("CAST(CONVERT({column} USING utf8mb4) AS BINARY) = CAST({param} AS BINARY)")
}

/// The server converts bound text to the column type (INT,
/// DECIMAL(65,30) and DATETIME(6) need no cast). Text is bound as bytes, and
/// `INSERT … VALUES` won't make JSON from a binary string (error 3144;
/// `UPDATE … SET` will), so JSON gets its character set.
fn write_param(_n: usize, ty: &ColumnType, _bytes: bool) -> String {
    if ty.category == TypeCategory::Json {
        "CONVERT(? USING utf8mb4)".to_string()
    } else {
        "?".to_string()
    }
}

/// BIT arrives as bytes (`b'101'` is `\x05`); `=` reads bound bytes as a
/// number's text and fails in strict mode, so they are compared as the
/// number they spell, zero bytes in front or not.
fn compare_param(n: usize, ty: &ColumnType, bytes: bool) -> String {
    let bit = crate::engines::base_name(&ty.engine_name) == "bit";
    if bytes && bit {
        "CONV(HEX(?), 16, 10)".to_string()
    } else {
        write_param(n, ty, bytes)
    }
}
