//! The only place driver errors become [`DbError`]. Postgres and MySQL both
//! report a SQLSTATE; each engine module refines with its own codes (MySQL
//! error numbers); SQLite has its own result codes; DuckDB names a kind in
//! its message.

use rt_core::DbError;

/// Classifies a SQLSTATE. `message` is the server's text, which names objects
/// but never row values for these classes, so it is safe to show and log.
/// A cut value bound as a parameter: writing it would store the cut.
/// A failure while connecting: a plain message becomes a connect failure;
/// a classified one (authentication, TLS…) stays as it is.
pub(crate) fn as_connect(e: DbError) -> DbError {
    match e {
        DbError::Other { message, .. } => DbError::Connect(message),
        other => other,
    }
}

pub(crate) fn truncated_param() -> DbError {
    DbError::other("a truncated value cannot be written; fetch the full value first")
}

/// A MongoDB value bound to SQL: there is no column type it is.
pub(crate) fn document_param() -> DbError {
    DbError::other("a MongoDB value can't be bound to SQL")
}

pub fn from_sqlstate(sqlstate: &str, message: &str) -> DbError {
    let message = message.to_string();
    match sqlstate {
        "28000" | "28P01" => DbError::Auth,
        "42601" => DbError::Syntax {
            message,
            code: Some(sqlstate.to_string()),
            position: None,
        },
        "42501" => DbError::Permission(message),
        "57014" | "70100" => DbError::Cancelled,
        "25006" => DbError::ReadOnly(message),
        "57P01" | "57P02" | "57P03" => DbError::ConnectionLost,
        s if s.starts_with("08") => DbError::ConnectionLost,
        s if s.starts_with("23") => DbError::Constraint {
            message,
            constraint: None,
        },
        _ => DbError::Other {
            position: None,
            code: Some(sqlstate.to_string()),
            message,
        },
    }
}

/// Classifies a SQLite error. SQLite reports syntax errors as plain
/// `SQLITE_ERROR`, so those are told apart by SQLite's own wording. The
/// message is SQLite's alone: rusqlite's `Display` for a prepare error appends
/// the whole statement, which may hold values, so it is never used.
pub fn from_sqlite(err: &rusqlite::Error) -> DbError {
    use rusqlite::ErrorCode as C;
    let (code, message, position) = match err {
        rusqlite::Error::SqliteFailure(e, msg) => {
            (*e, msg.clone().unwrap_or_else(|| e.to_string()), None)
        }
        rusqlite::Error::SqlInputError {
            error,
            msg,
            sql,
            offset,
        } => {
            // A byte offset; Postgres reports a 1-based character position, so match it.
            let position = usize::try_from(*offset)
                .ok()
                .and_then(|o| sql.get(..o))
                .and_then(|before| u32::try_from(before.chars().count() + 1).ok());
            (*error, msg.clone(), position)
        }
        other => {
            return DbError::other(other.to_string());
        }
    };
    match code.code {
        C::OperationInterrupted => DbError::Cancelled,
        C::ReadOnly => DbError::ReadOnly(message),
        C::ConstraintViolation => DbError::Constraint {
            message,
            constraint: None,
        },
        C::PermissionDenied | C::AuthorizationForStatementDenied => DbError::Permission(message),
        C::CannotOpen | C::NotADatabase => DbError::Connect(message),
        C::Unknown if message.contains("syntax error") || message.contains("incomplete input") => {
            DbError::Syntax {
                message,
                code: Some("SQLITE_ERROR".into()),
                position,
            }
        }
        _ => DbError::Other {
            position: None,
            code: Some(format!("SQLITE_{}", code.extended_code)),
            message,
        },
    }
}

/// Classifies a DuckDB error by its message's kind (`Catalog Error: …`);
/// DuckDB's error codes don't tell them apart. The `LINE 1: …` excerpt
/// DuckDB appends quotes the statement, so it is cut, and its caret
/// becomes the position. `sql` is the statement, for that position.
pub fn from_duckdb(err: &duckdb::Error, sql: Option<&str>) -> DbError {
    let duckdb::Error::DuckDBFailure(_, Some(text)) = err else {
        return DbError::other(err.to_string());
    };
    let (message, position) = duck_excerpt(text, sql);
    let (kind, rest) = message
        .split_once(" Error: ")
        .unwrap_or(("", message.as_str()));
    let rest = rest.to_string();
    match kind {
        "Parser" => DbError::Syntax {
            message: rest,
            code: Some("Parser".into()),
            position,
        },
        "Constraint" => DbError::Constraint {
            message: without_key(&rest),
            constraint: None,
        },
        "Permission" => DbError::Permission(rest),
        "INTERRUPT" => DbError::Cancelled,
        "TransactionContext" if rest.contains("transaction is aborted") => DbError::Other {
            code: Some(rt_sql::engines::duckdb::FAILED_TRANSACTION.into()),
            message: rest,
            position,
        },
        "Invalid Input" if rest.contains("read-only mode") => DbError::ReadOnly(rest),
        _ => DbError::Other {
            code: (!kind.is_empty()).then(|| kind.to_string()),
            message,
            position,
        },
    }
}

/// A constraint message without the key's values (`Duplicate key "id: 1"
/// violates…`, `…because key "id: 9" does not exist…`).
fn without_key(message: &str) -> String {
    match (message.find("key \""), message.rfind('"')) {
        (Some(start), Some(end)) if end > start + 4 => {
            format!("{}key{}", &message[..start], &message[end + 1..])
        }
        _ => message.to_string(),
    }
}

/// The message without DuckDB's `LINE n: …` excerpt, and the 1-based
/// character position its caret marks in `sql`.
fn duck_excerpt(text: &str, sql: Option<&str>) -> (String, Option<u32>) {
    let Some(at) = text.find("\nLINE ") else {
        return (text.trim().to_string(), None);
    };
    let message = text[..at].trim().to_string();
    let excerpt = &text[at + 1..];
    let mut lines = excerpt.lines();
    // Only where DuckDB shows the whole line: a long one is cut to fit.
    let position = (|| {
        let shown = lines.next()?;
        let caret = lines.next()?;
        let (label, line_text) = shown.split_once(": ")?;
        let line: usize = label.strip_prefix("LINE ")?.parse().ok()?;
        let lines_before: Vec<&str> = sql?.split('\n').collect();
        if lines_before
            .get(line.checked_sub(1)?)?
            .trim_end_matches('\r')
            != line_text
        {
            return None;
        }
        let column = caret.find('^')?.checked_sub(label.len() + 2)?;
        let before: usize = lines_before[..line - 1]
            .iter()
            .map(|l| l.chars().count() + 1)
            .sum();
        u32::try_from(before + column + 1).ok()
    })();
    (message, position)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duckdb_messages() {
        let fail =
            |m: &str| duckdb::Error::DuckDBFailure(duckdb::ffi::Error::new(1), Some(m.to_string()));
        let sql = "SELECT * FORM t";
        let e = from_duckdb(
            &fail(
                "Parser Error: syntax error at or near \"FORM\"\n\nLINE 1: SELECT * FORM t\n                 ^",
            ),
            Some(sql),
        );
        assert_eq!(
            e,
            DbError::Syntax {
                message: "syntax error at or near \"FORM\"".into(),
                code: Some("Parser".into()),
                position: Some(10),
            }
        );
        assert_eq!(
            from_duckdb(&fail("INTERRUPT Error: Interrupted!"), None),
            DbError::Cancelled
        );
        assert_eq!(
            from_duckdb(
                &fail("Constraint Error: Duplicate key \"id: 1\" violates primary key constraint."),
                None
            ),
            DbError::Constraint {
                message: "Duplicate key violates primary key constraint.".into(),
                constraint: None
            }
        );
        assert!(matches!(
            from_duckdb(&fail("TransactionContext Error: Current transaction is aborted (please ROLLBACK)"), None),
            DbError::Other { code: Some(c), .. } if c == "25P02"
        ));
        assert_eq!(
            from_duckdb(
                &fail("Catalog Error: Table with name nope does not exist!"),
                None
            ),
            DbError::Other {
                code: Some("Catalog".into()),
                message: "Catalog Error: Table with name nope does not exist!".into(),
                position: None,
            }
        );
    }

    #[test]
    fn sqlstates() {
        let cases: &[(&str, DbError)] = &[
            ("28P01", DbError::Auth),
            ("28000", DbError::Auth),
            (
                "42601",
                DbError::Syntax {
                    message: "m".into(),
                    code: Some("42601".into()),
                    position: None,
                },
            ),
            ("42501", DbError::Permission("m".into())),
            ("57014", DbError::Cancelled),
            ("70100", DbError::Cancelled),
            ("25006", DbError::ReadOnly("m".into())),
            ("57P01", DbError::ConnectionLost),
            ("08006", DbError::ConnectionLost),
            (
                "23505",
                DbError::Constraint {
                    message: "m".into(),
                    constraint: None,
                },
            ),
            (
                "XX000",
                DbError::Other {
                    position: None,
                    code: Some("XX000".into()),
                    message: "m".into(),
                },
            ),
        ];
        for (code, expected) in cases {
            assert_eq!(&from_sqlstate(code, "m"), expected, "{code}");
        }
    }
}
