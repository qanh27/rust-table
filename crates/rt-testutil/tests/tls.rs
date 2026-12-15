//! M1-08: TLS modes against generated certificates (`dev/tls-up.sh`), on
//! Postgres 17 and MySQL 8.4. The server certificate is valid for
//! `localhost` only, so `127.0.0.1` is the wrong host; a second server per
//! engine has an expired certificate; `other-ca.crt` is the wrong CA.
//! Skipped unless `RT_TEST_PGTLS`/`RT_TEST_MYTLS` (and the `_EXPIRED`
//! variants and `RT_TEST_TLS_DIR`) are set.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use rt_core::{ConnectionConfig, DbError, Endpoint, Secret, TlsMode, Value};
use rt_driver::{ExecOutcome, ResultEvent, Session};
use rt_testutil::session_suite::collect;

struct Server {
    config: ConnectionConfig,
    secret: Option<Secret>,
    dir: PathBuf,
}

fn server(var: &str) -> Option<Server> {
    let url = std::env::var(var).ok()?;
    let dir = PathBuf::from(std::env::var("RT_TEST_TLS_DIR").ok()?);
    let (config, secret) = rt_testutil::config_from_url(&url, var).unwrap();
    Some(Server {
        config,
        secret,
        dir,
    })
}

impl Server {
    /// The config with `mode`, the CA file `ca` (in the cert dir) and `host`.
    fn with(&self, mode: TlsMode, ca: Option<&str>, host: &str) -> ConnectionConfig {
        let mut c = self.config.clone();
        c.tls.mode = mode;
        c.tls.ca_file = ca.map(|f| self.dir.join(f));
        if let Endpoint::Tcp { host: h, .. } = &mut c.endpoint {
            *h = host.to_string();
        }
        c
    }

    fn port(&self) -> u16 {
        match self.config.endpoint {
            Endpoint::Tcp { port, .. } => port,
            _ => unreachable!(),
        }
    }

    async fn connect(&self, c: &ConnectionConfig) -> Result<Box<dyn Session>, DbError> {
        self.connect_via(c, None).await
    }

    async fn connect_via(
        &self,
        c: &ConnectionConfig,
        via: Option<SocketAddr>,
    ) -> Result<Box<dyn Session>, DbError> {
        tokio::time::timeout(
            Duration::from_secs(20),
            rt_driver::connect(c, self.secret.as_ref(), via),
        )
        .await
        .expect("connect timed out")
    }
}

async fn scalar(s: &mut Box<dyn Session>, sql: &str) -> Option<String> {
    let (r, events) = collect(s, sql, &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed), "{sql}");
    events.into_iter().find_map(|e| match e {
        ResultEvent::Rows(rows) => rows.first().and_then(|r| match &r[0] {
            Value::Text(t) => Some(t.to_string()),
            _ => None,
        }),
        _ => None,
    })
}

/// Whether the session's own connection is encrypted.
async fn encrypted(s: &mut Box<dyn Session>, postgres: bool) -> bool {
    if postgres {
        scalar(
            s,
            "SELECT ssl::text FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
        )
        .await
            == Some("true".into())
    } else {
        scalar(s, "SHOW SESSION STATUS LIKE 'Ssl_version'")
            .await
            .is_some()
            && scalar(
                s,
                "SELECT VARIABLE_VALUE FROM performance_schema.session_status \
                 WHERE VARIABLE_NAME = 'Ssl_version'",
            )
            .await
            .is_some_and(|v| v.starts_with("TLS"))
    }
}

fn tls_error(r: Result<Box<dyn Session>, DbError>, expected: &str, case: &str) {
    match r {
        Err(DbError::Tls(m)) => assert!(m.contains(expected), "{case}: {m}"),
        Err(e) => panic!("{case}: expected a TLS error, got {e:?}"),
        Ok(_) => panic!("{case}: connected"),
    }
}

/// The cases both engines share; `postgres` picks the status query.
async fn shared(good: &Server, expired: &Server, postgres: bool) {
    use TlsMode::*;
    // verify-full with the right CA and name.
    let mut s = good
        .connect(&good.with(VerifyFull, Some("ca.crt"), "localhost"))
        .await
        .unwrap();
    assert!(encrypted(&mut s, postgres).await);
    // Wrong host: verify-full refuses, verify-ca and require accept.
    tls_error(
        good.connect(&good.with(VerifyFull, Some("ca.crt"), "127.0.0.1"))
            .await,
        "isn't valid for 127.0.0.1",
        "wrong host",
    );
    for mode in [VerifyCa, Require] {
        let mut s = good
            .connect(&good.with(mode, Some("ca.crt"), "127.0.0.1"))
            .await
            .unwrap();
        assert!(encrypted(&mut s, postgres).await, "{mode:?}");
    }
    // Through a tunnel: the address is the local port, the name is the host typed.
    let via = SocketAddr::from(([127, 0, 0, 1], good.port()));
    let mut s = good
        .connect_via(
            &good.with(VerifyFull, Some("ca.crt"), "localhost"),
            Some(via),
        )
        .await
        .unwrap();
    assert!(encrypted(&mut s, postgres).await);
    // Wrong CA: refused by every mode that checks, including require with a CA file.
    for mode in [VerifyFull, VerifyCa, Require] {
        tls_error(
            good.connect(&good.with(mode, Some("other-ca.crt"), "localhost"))
                .await,
            "isn't signed by a trusted CA",
            &format!("wrong CA, {mode:?}"),
        );
    }
    // The system's roots don't include the test CA.
    tls_error(
        good.connect(&good.with(VerifyFull, None, "localhost"))
            .await,
        "isn't signed by a trusted CA",
        "system roots",
    );
    // Require without a CA file checks nothing; prefer uses TLS when offered.
    for mode in [Require, Prefer] {
        let mut s = good
            .connect(&good.with(mode, None, "127.0.0.1"))
            .await
            .unwrap();
        assert!(encrypted(&mut s, postgres).await, "{mode:?}");
    }
    // Expired: refused when checked (the date is part of the chain), not otherwise.
    for mode in [VerifyFull, VerifyCa] {
        tls_error(
            expired
                .connect(&expired.with(mode, Some("ca.crt"), "localhost"))
                .await,
            "has expired",
            &format!("expired, {mode:?}"),
        );
    }
    let mut s = expired
        .connect(&expired.with(Require, None, "localhost"))
        .await
        .unwrap();
    assert!(encrypted(&mut s, postgres).await);
    // Half a client identity is refused before connecting.
    let mut c = good.with(Require, None, "localhost");
    c.tls.client_cert = Some(good.dir.join("client.crt"));
    tls_error(good.connect(&c).await, "needs both", "half identity");
}

/// `certuser` must show `client.crt`; both engines refuse it without.
async fn client_certificate(good: &Server, create_user: &str) {
    let mut admin = good
        .connect(&good.with(TlsMode::Require, None, "localhost"))
        .await
        .unwrap();
    let (r, events) = collect(&mut admin, create_user, &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed), "{events:?}");
    let mut c = good.with(TlsMode::VerifyFull, Some("ca.crt"), "localhost");
    c.user = Some("certuser".into());
    assert!(
        good.connect(&c).await.is_err(),
        "connected without a client certificate"
    );
    c.tls.client_cert = Some(good.dir.join("client.crt"));
    c.tls.client_key = Some(good.dir.join("client.key"));
    let mut s = good.connect(&c).await.unwrap();
    assert!(scalar(&mut s, "SELECT 1").await.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres() {
    let (Some(good), Some(expired)) = (server("RT_TEST_PGTLS"), server("RT_TEST_PGTLS_EXPIRED"))
    else {
        return;
    };
    shared(&good, &expired, true).await;
    // The server also takes plain connections.
    let mut s = good
        .connect(&good.with(TlsMode::Disable, None, "localhost"))
        .await
        .unwrap();
    assert!(!encrypted(&mut s, true).await);
    client_certificate(
        &good,
        "DO $$ BEGIN \
           IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'certuser') THEN \
             CREATE ROLE certuser LOGIN PASSWORD 'rt'; \
           END IF; END $$",
    )
    .await;
    // Cancel opens its own connection, with the session's TLS.
    let mut s = good
        .connect(&good.with(TlsMode::VerifyFull, Some("ca.crt"), "localhost"))
        .await
        .unwrap();
    let cancel = s.cancel_handle();
    let canceller = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel().await
    });
    let (r, _) = collect(&mut s, "SELECT pg_sleep(30)", &[]).await;
    assert_eq!(canceller.await.unwrap(), Ok(()));
    assert!(matches!(r, Err(DbError::Cancelled)), "{r:?}");
}

/// A server without TLS: prefer connects in plain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_prefer_falls_back() {
    let Some(db) = rt_testutil::pg(17) else {
        return;
    };
    let (mut c, secret) = db.config().unwrap();
    c.tls.mode = TlsMode::Prefer;
    let mut s = rt_driver::connect(&c, secret.as_ref(), None).await.unwrap();
    assert!(!encrypted(&mut s, true).await);
    c.tls.mode = TlsMode::Require;
    let r = rt_driver::connect(&c, secret.as_ref(), None).await;
    assert!(
        matches!(r, Err(DbError::Tls(ref m)) if m.contains("doesn't offer TLS")),
        "{:?}",
        r.err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mysql() {
    let (Some(good), Some(expired)) = (server("RT_TEST_MYTLS"), server("RT_TEST_MYTLS_EXPIRED"))
    else {
        return;
    };
    shared(&good, &expired, false).await;
    // The server requires TLS (require_secure_transport): disable is refused by it.
    assert!(
        good.connect(&good.with(TlsMode::Disable, None, "localhost"))
            .await
            .is_err()
    );
    client_certificate(
        &good,
        "CREATE USER IF NOT EXISTS certuser IDENTIFIED BY 'rt' REQUIRE X509",
    )
    .await;
}
