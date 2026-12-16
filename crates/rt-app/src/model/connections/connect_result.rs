//! What Test and Connect say, with hints by error class, without GPUI.

use std::time::Duration;

use rt_core::{DbError, ServerInfo, SshError};

/// The note under the form's actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    Ok(String),
    Failed {
        /// The class, in 700.
        title: String,
        hint: String,
        /// The driver's message, when it adds something.
        detail: Option<String>,
    },
}

/// "Connected in 182 ms through the tunnel. PostgreSQL 16.4."
pub fn connected(server: &ServerInfo, elapsed: Duration, tunnel: bool) -> Note {
    let v = server.version;
    let version = if v.patch == 0 {
        format!("{}.{}", v.major, v.minor)
    } else {
        format!("{}.{}.{}", v.major, v.minor, v.patch)
    };
    Note::Ok(format!(
        "Connected in {} ms{}. {} {version}.",
        elapsed.as_millis(),
        if tunnel { " through the tunnel" } else { "" },
        server.product.name(),
    ))
}

/// The class and its hint. An unknown SSH host is asked about in a sheet;
/// this is its note if the sheet is cancelled.
pub fn failed(e: &DbError) -> Note {
    let note = |title: &str, hint: &str, detail: Option<&str>| Note::Failed {
        title: title.to_string(),
        hint: hint.to_string(),
        detail: detail.map(str::to_string).filter(|d| !d.trim().is_empty()),
    };
    match e {
        DbError::Connect(d) => note(
            "Couldn't reach the server.",
            "Check the host and port, and that the server accepts connections from this Mac.",
            Some(d),
        ),
        DbError::Auth => note(
            "The server refused the user or password.",
            "Check the user and password.",
            None,
        ),
        DbError::Tls(d) => note(
            "The TLS handshake failed.",
            "Check the TLS mode and the CA certificate.",
            Some(d),
        ),
        DbError::Timeout => note(
            "The server didn't answer in time.",
            "Check the host, and any firewall or VPN between.",
            None,
        ),
        DbError::Cancelled => note(
            "No password was given.",
            "Connect again to be asked for it.",
            None,
        ),
        DbError::Ssh(SshError::Auth) => note(
            "The SSH server refused the login.",
            "Check the SSH user and the key, passphrase or password.",
            None,
        ),
        DbError::Ssh(SshError::Passphrase) => note(
            "The key's passphrase is missing or wrong.",
            "Check the key's passphrase.",
            None,
        ),
        DbError::Ssh(SshError::HostKeyChanged {
            host, fingerprint, ..
        }) => Note::Failed {
            title: format!("The SSH host key of {host} has changed."),
            hint: format!(
                "It now shows {fingerprint}. The server may have been reinstalled, or someone may be intercepting the connection. If the change is expected, remove the old key from ~/.ssh/known_hosts."
            ),
            detail: None,
        },
        DbError::Ssh(SshError::UnknownHost {
            host, fingerprint, ..
        }) => Note::Failed {
            title: format!("{host} isn't trusted yet."),
            hint: format!(
                "Its key's fingerprint is {fingerprint}. Trust it only if it matches the SSH server's own."
            ),
            detail: None,
        },
        DbError::Ssh(SshError::Other(d)) => note(
            "The SSH tunnel didn't open.",
            "Check the SSH host, port and user.",
            Some(d),
        ),
        other => note(&other.to_string(), "", None),
    }
}

/// A statement's failure for its error banner: the class, the server's message, the server's code.
pub fn statement_failed(e: &DbError) -> (String, String, Option<String>) {
    let class = |c: &str, m: &str| (c.to_string(), m.to_string(), None);
    match e {
        DbError::Syntax { message, code, .. } => {
            ("Syntax error.".into(), message.clone(), code.clone())
        }
        DbError::Constraint { message, .. } => class("A constraint was violated.", message),
        DbError::Other { code, message, .. } => (
            "The statement failed.".into(),
            message.clone(),
            code.clone(),
        ),
        DbError::ReadOnly(m) => class("Refused by safe mode.", m),
        DbError::Permission(m) => (
            "Permission denied.".into(),
            format!("{m}. Your user lacks the privilege: ask for it, or connect as another user."),
            None,
        ),
        DbError::Timeout => class(
            "The statement timed out.",
            "It ran longer than the query timeout and was cancelled.",
        ),
        DbError::ConnectionLost => class(
            "The connection was lost.",
            "Run the statement again to reconnect.",
        ),
        other => match failed(other) {
            Note::Failed { title, hint, .. } => (title, hint, None),
            Note::Ok(t) => (t, String::new(), None),
        },
    }
}

#[cfg(test)]
mod tests {
    use rt_core::{Product, Version};

    use super::*;

    #[test]
    fn statement_failures() {
        let cases = [
            (
                DbError::Syntax {
                    message: "near FORM".into(),
                    code: Some("42601".into()),
                    position: Some(10),
                },
                ("Syntax error.", "near FORM", Some("42601")),
            ),
            (
                DbError::Other {
                    position: None,
                    code: Some("42703".into()),
                    message: "column nope does not exist".into(),
                },
                (
                    "The statement failed.",
                    "column nope does not exist",
                    Some("42703"),
                ),
            ),
            (
                DbError::Constraint {
                    message: "duplicate key".into(),
                    constraint: None,
                },
                ("A constraint was violated.", "duplicate key", None),
            ),
            (
                DbError::Timeout,
                (
                    "The statement timed out.",
                    "It ran longer than the query timeout and was cancelled.",
                    None,
                ),
            ),
        ];
        for (e, (class, message, code)) in cases {
            let got = statement_failed(&e);
            assert_eq!(
                (got.0.as_str(), got.1.as_str(), got.2.as_deref()),
                (class, message, code),
                "{e:?}"
            );
        }
    }

    fn title_hint(e: DbError) -> (String, String) {
        match failed(&e) {
            Note::Failed { title, hint, .. } => (title, hint),
            Note::Ok(t) => panic!("{t}"),
        }
    }

    #[test]
    fn each_class_has_its_hint() {
        let cases = [
            (
                DbError::Connect("Connection refused".into()),
                "Check the host and port",
            ),
            (DbError::Auth, "Check the user and password."),
            (
                DbError::Tls("bad cert".into()),
                "Check the TLS mode and the CA certificate.",
            ),
            (DbError::Ssh(SshError::Auth), "Check the SSH user"),
            (
                DbError::Ssh(SshError::HostKeyChanged {
                    host: "bastion".into(),
                    port: 22,
                    fingerprint: "SHA256:abc".into(),
                }),
                "It now shows SHA256:abc.",
            ),
            (
                DbError::Ssh(SshError::UnknownHost {
                    host: "bastion".into(),
                    port: 22,
                    fingerprint: "SHA256:abc".into(),
                    key: "ssh-ed25519 AAAA".into(),
                }),
                "Its key's fingerprint is SHA256:abc.",
            ),
            (DbError::Timeout, "firewall"),
            (DbError::Cancelled, "asked for it"),
        ];
        for (e, hint) in cases {
            let (title, got) = title_hint(e.clone());
            assert!(got.starts_with(hint) || got.contains(hint), "{e:?}: {got}");
            assert!(!title.is_empty());
        }
        // The driver's message comes along when there is one.
        assert!(matches!(
            failed(&DbError::Connect("refused".into())),
            Note::Failed { detail: Some(d), .. } if d == "refused"
        ));
        assert!(matches!(
            failed(&DbError::Auth),
            Note::Failed { detail: None, .. }
        ));
    }

    #[test]
    fn success_names_product_version_and_latency() {
        let pg = ServerInfo {
            product: Product::Postgres,
            version: Version {
                major: 16,
                minor: 4,
                patch: 0,
            },
        };
        assert_eq!(
            connected(&pg, Duration::from_millis(182), true),
            Note::Ok("Connected in 182 ms through the tunnel. PostgreSQL 16.4.".into())
        );
        let maria = ServerInfo {
            product: Product::MariaDb,
            version: Version {
                major: 11,
                minor: 4,
                patch: 3,
            },
        };
        assert_eq!(
            connected(&maria, Duration::from_millis(7), false),
            Note::Ok("Connected in 7 ms. MariaDB 11.4.3.".into())
        );
    }
}
