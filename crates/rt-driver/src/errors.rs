//! The only place driver errors become [`DbError`]. Postgres and MySQL both
//! report a SQLSTATE; each engine module refines with its own codes (MySQL
//! error numbers); SQLite has its own result codes.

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

#[cfg(test)]
mod tests {
    use super::*;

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
