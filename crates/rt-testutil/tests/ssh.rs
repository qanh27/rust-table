//! M1-09: SSH tunnels against the compose SSH server (`dev/ssh-up.sh`):
//! host keys (unknown, trusted, changed, the user's file read only), each
//! auth method and its failures, a Postgres session and its cancel through
//! the tunnel, and the port freed on drop. Skipped unless `RT_TEST_SSH`,
//! `RT_TEST_SSH_KEYS` and `RT_TEST_SSH_DB` are set.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

use rt_core::{ConnectionConfig, DbError, Secret, SecretRef, SshAuth, SshConfig, SshError};
use rt_driver::tunnel::{self, SshEnv, Tunnel};
use rt_driver::{ExecOutcome, ResultEvent};
use rt_testutil::session_suite::collect;

struct Setup {
    db: ConnectionConfig,
    db_secret: Option<Secret>,
    ssh_host: String,
    ssh_port: u16,
    ssh_password: String,
    keys: PathBuf,
    dir: PathBuf,
}

fn setup(name: &str) -> Option<Setup> {
    let ssh = std::env::var("RT_TEST_SSH").ok()?;
    let keys = PathBuf::from(std::env::var("RT_TEST_SSH_KEYS").ok()?);
    let db_url = std::env::var("RT_TEST_SSH_DB").ok()?;
    // ssh://user:password@host:port
    let rest = ssh.split_once("://").unwrap().1;
    let (auth, host_port) = rest.split_once('@').unwrap();
    let (_, password) = auth.split_once(':').unwrap();
    let (host, port) = host_port.rsplit_once(':').unwrap();
    let (db, db_secret) = rt_testutil::config_from_url(&db_url, name).unwrap();
    let dir = std::env::temp_dir().join(format!("rt-ssh-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Some(Setup {
        db,
        db_secret,
        ssh_host: host.to_string(),
        ssh_port: port.parse().unwrap(),
        ssh_password: password.to_string(),
        keys,
        dir,
    })
}

impl Setup {
    fn cfg(&self, auth: SshAuth) -> ConnectionConfig {
        let mut c = self.db.clone();
        c.ssh = Some(SshConfig {
            host: self.ssh_host.clone(),
            port: self.ssh_port,
            user: "rt".into(),
            auth,
            secret: SecretRef::Keychain,
            use_system_ssh: false,
        });
        c
    }

    /// Our known_hosts (in the temp dir) and no user file or agent.
    fn env(&self) -> SshEnv {
        SshEnv {
            known_hosts: Some(self.dir.join("known_hosts")),
            user_known_hosts: None,
            agent: None,
            config: None,
            ..SshEnv::default()
        }
    }

    async fn open(
        &self,
        auth: SshAuth,
        secret: Option<&str>,
        env: &SshEnv,
    ) -> Result<Box<dyn Tunnel>, DbError> {
        let secret = secret.map(Secret::new);
        tokio::time::timeout(
            Duration::from_secs(20),
            tunnel::open(&self.cfg(auth), secret.as_ref(), env),
        )
        .await
        .expect("tunnel open timed out")
    }

    /// Trusts the server's key in our file (as the UI does after asking).
    async fn trust(&self) -> SshEnv {
        let env = self.env();
        let err = self
            .open(SshAuth::Password, Some(&self.ssh_password), &env)
            .await;
        let Err(DbError::Ssh(SshError::UnknownHost { key, .. })) = err else {
            panic!("expected an unknown host, got {:?}", err.err());
        };
        tunnel::trust_host(
            env.known_hosts.as_deref().unwrap(),
            &self.ssh_host,
            self.ssh_port,
            &key,
        )
        .unwrap();
        env
    }

    fn key(&self, name: &str) -> SshAuth {
        SshAuth::Key {
            path: self.keys.join(name),
        }
    }
}

fn ssh_error(r: Result<Box<dyn Tunnel>, DbError>) -> SshError {
    match r {
        Err(DbError::Ssh(e)) => e,
        Err(e) => panic!("expected an SSH error, got {e:?}"),
        Ok(_) => panic!("the tunnel opened"),
    }
}

/// Connects to the database through `t` and checks it is the one behind the
/// SSH server (its address is the compose network's, not the local port's).
async fn query_through(s: &Setup, t: &dyn Tunnel) {
    let mut session = rt_driver::connect(&s.db, s.db_secret.as_ref(), Some(t.local_addr()))
        .await
        .unwrap();
    let (r, events) = collect(&mut session, "SELECT inet_server_addr()::text", &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed));
    let addr = events.iter().find_map(|e| match e {
        ResultEvent::Rows(rows) => rows[0][0].as_text().map(str::to_string),
        _ => None,
    });
    assert!(
        addr.is_some_and(|a| !a.starts_with("127.")),
        "local address seen"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_keys() {
    let Some(s) = setup("host_keys") else {
        return;
    };
    // Unknown: refused with the fingerprint and the key to record.
    let env = s.env();
    let e = ssh_error(s.open(SshAuth::Password, Some(&s.ssh_password), &env).await);
    let SshError::UnknownHost {
        host,
        port,
        fingerprint,
        key,
    } = e
    else {
        panic!("{e:?}")
    };
    assert_eq!((host.as_str(), port), (s.ssh_host.as_str(), s.ssh_port));
    assert!(fingerprint.starts_with("SHA256:"), "{fingerprint}");
    assert!(key.starts_with("ssh-"), "{key}");

    // Trusted: recorded in our file, then accepted.
    let env = s.trust().await;
    let t = s
        .open(SshAuth::Password, Some(&s.ssh_password), &env)
        .await
        .unwrap();
    query_through(&s, t.as_ref()).await;

    // Only in the user's file: accepted, and that file is never written.
    let user = s.dir.join("user_known_hosts");
    std::fs::copy(env.known_hosts.as_ref().unwrap(), &user).unwrap();
    let before = std::fs::read(&user).unwrap();
    let user_only = SshEnv {
        known_hosts: Some(s.dir.join("empty_known_hosts")),
        user_known_hosts: Some(user.clone()),
        agent: None,
        config: None,
        ..SshEnv::default()
    };
    s.open(SshAuth::Password, Some(&s.ssh_password), &user_only)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&user).unwrap(), before);
    assert!(!s.dir.join("empty_known_hosts").exists());

    // Changed: another key recorded for the host, in either file, is refused
    // even when the other file has the right one.
    let recorded = std::fs::read_to_string(&user).unwrap();
    let host_field = recorded.split_whitespace().next().unwrap();
    let other_key = std::fs::read_to_string(s.keys.join("id_plain.pub")).unwrap();
    let other_key = other_key.split_whitespace().nth(1).unwrap();
    std::fs::write(&user, format!("{host_field} ssh-ed25519 {other_key}\n")).unwrap();
    let both = SshEnv {
        known_hosts: env.known_hosts.clone(),
        user_known_hosts: Some(user),
        agent: None,
        config: None,
        ..SshEnv::default()
    };
    let e = ssh_error(
        s.open(SshAuth::Password, Some(&s.ssh_password), &both)
            .await,
    );
    assert!(
        matches!(&e, SshError::HostKeyChanged { fingerprint, .. } if fingerprint.starts_with("SHA256:")),
        "{e:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_methods() {
    let Some(s) = setup("auth") else {
        return;
    };
    let env = s.trust().await;
    // Password.
    s.open(SshAuth::Password, Some(&s.ssh_password), &env)
        .await
        .unwrap();
    assert_eq!(
        ssh_error(s.open(SshAuth::Password, Some("wrong"), &env).await),
        SshError::Auth
    );
    assert_eq!(
        ssh_error(s.open(SshAuth::Password, None, &env).await),
        SshError::Auth
    );
    // Key, plain and encrypted.
    let t = s.open(s.key("id_plain"), None, &env).await.unwrap();
    query_through(&s, t.as_ref()).await;
    s.open(s.key("id_enc"), Some("spike pass"), &env)
        .await
        .unwrap();
    assert_eq!(
        ssh_error(s.open(s.key("id_enc"), Some("wrong"), &env).await),
        SshError::Passphrase
    );
    assert_eq!(
        ssh_error(s.open(s.key("id_enc"), None, &env).await),
        SshError::Passphrase
    );
    assert!(matches!(
        ssh_error(s.open(s.key("missing"), None, &env).await),
        SshError::Other(m) if m.contains("can't read the key")
    ));
    // A key the server doesn't know.
    let stranger = s.dir.join("stranger");
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&stranger)
        .status()
        .unwrap();
    assert!(made.success());
    assert_eq!(
        ssh_error(s.open(SshAuth::Key { path: stranger }, None, &env).await),
        SshError::Auth
    );
    // Agent: ours, holding id_agent; then one holding nothing.
    let agent = Agent::start(&s.dir.join("agent.sock"), Some(&s.keys.join("id_agent")));
    let with_agent = SshEnv {
        agent: Some(agent.socket.clone()),
        ..env.clone()
    };
    let t = s.open(SshAuth::Agent, None, &with_agent).await.unwrap();
    query_through(&s, t.as_ref()).await;
    let empty = Agent::start(&s.dir.join("empty.sock"), None);
    let with_empty = SshEnv {
        agent: Some(empty.socket.clone()),
        ..env.clone()
    };
    assert_eq!(
        ssh_error(s.open(SshAuth::Agent, None, &with_empty).await),
        SshError::Auth
    );
    assert!(matches!(
        ssh_error(s.open(SshAuth::Agent, None, &env).await),
        SshError::Other(m) if m.contains("no SSH agent")
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_through_the_tunnel_and_close() {
    let Some(s) = setup("cancel") else {
        return;
    };
    let env = s.trust().await;
    let t = s
        .open(SshAuth::Password, Some(&s.ssh_password), &env)
        .await
        .unwrap();
    let local = t.local_addr();
    let mut session = rt_driver::connect(&s.db, s.db_secret.as_ref(), Some(local))
        .await
        .unwrap();
    // The cancel request goes to the session's address: the tunnel's port.
    let cancel = session.cancel_handle();
    let canceller = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel().await
    });
    let (r, _) = collect(&mut session, "SELECT pg_sleep(30)", &[]).await;
    assert_eq!(canceller.await.unwrap(), Ok(()));
    assert_eq!(r, Err(DbError::Cancelled));
    // Dropping the tunnel frees its port.
    drop(session);
    drop(t);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(tokio::net::TcpStream::connect(local).await.is_err());
}

/// An `ssh-agent` of the test's own, killed on drop.
struct Agent {
    child: Child,
    socket: PathBuf,
}

impl Agent {
    fn start(socket: &Path, key: Option<&Path>) -> Agent {
        let child = Command::new("ssh-agent")
            .args(["-D", "-a"])
            .arg(socket)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Some(key) = key {
            let added = Command::new("ssh-add")
                .arg(key)
                .env("SSH_AUTH_SOCK", socket)
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(added.success());
        }
        Agent {
            child,
            socket: socket.to_path_buf(),
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The client address Postgres sees for a session through `t`.
async fn client_addr(s: &Setup, t: &dyn Tunnel) -> String {
    let mut session = rt_driver::connect(&s.db, s.db_secret.as_ref(), Some(t.local_addr()))
        .await
        .unwrap();
    let (r, events) = collect(&mut session, "SELECT inet_client_addr()::text", &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed));
    events
        .iter()
        .find_map(|e| match e {
            ResultEvent::Rows(rows) => rows[0][0].as_text().map(str::to_string),
            _ => None,
        })
        .unwrap()
}

/// M1-33: through two SSH servers (the published `ssh`, then `ssh2`, which
/// only `ssh` can reach) from nothing but a `~/.ssh/config` entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jump_host_from_the_ssh_config() {
    let Some(s) = setup("jump") else {
        return;
    };
    let key = s.keys.join("id_plain");
    let config = s.dir.join("config");
    std::fs::write(
        &config,
        format!(
            "Host rt-jump\n  HostName {}\n  Port {}\n  User rt\n  IdentityFile {}\n\
             Host rt-inner\n  HostName ssh2\n  Port 2222\n  User rt\n  IdentityFile {}\n  ProxyJump rt-jump\n\
             Host loop-a\n  ProxyJump loop-b\nHost loop-b\n  ProxyJump loop-a\n",
            s.ssh_host,
            s.ssh_port,
            key.display(),
            key.display()
        ),
    )
    .unwrap();
    let env = SshEnv {
        config: Some(config),
        ..s.env()
    };
    let only_alias = |host: &str| {
        let mut c = s.db.clone();
        c.ssh = Some(SshConfig {
            host: host.into(),
            port: 22,
            user: String::new(),
            auth: SshAuth::Agent,
            secret: SecretRef::None,
            use_system_ssh: false,
        });
        c
    };
    // Each hop's host key is unknown at first: trust them as the UI would.
    let mut trusted = Vec::new();
    let t = loop {
        match tunnel::open(&only_alias("rt-inner"), None, &env).await {
            Ok(t) => break t,
            Err(DbError::Ssh(SshError::UnknownHost {
                host, port, key, ..
            })) => {
                tunnel::trust_host(env.known_hosts.as_deref().unwrap(), &host, port, &key).unwrap();
                trusted.push(format!("{host}:{port}"));
                assert!(trusted.len() <= 2, "{trusted:?}");
            }
            Err(e) => panic!("{e:?}"),
        }
    };
    assert_eq!(
        trusted,
        [
            format!("{}:{}", s.ssh_host, s.ssh_port),
            "ssh2:2222".to_string()
        ]
    );
    // The database sees the connection come from ssh2, not from ssh.
    let through_both = client_addr(&s, t.as_ref()).await;
    let direct = s
        .open(SshAuth::Password, Some(&s.ssh_password), &env)
        .await
        .unwrap();
    let through_one = client_addr(&s, direct.as_ref()).await;
    assert_ne!(through_both, through_one);
    // A ProxyJump loop is refused, not followed forever.
    assert!(matches!(
        ssh_error(tunnel::open(&only_alias("loop-a"), None, &env).await),
        SshError::Other(m) if m.contains("more than 5")
    ));
}

/// M1-34: "Use system ssh" runs `ssh -N -L` with the same host-key files and
/// reports the same errors as the built-in client.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn system_ssh() {
    let Some(s) = setup("system") else {
        return;
    };
    let system = |auth: SshAuth| {
        let mut c = s.cfg(auth);
        if let Some(ssh) = c.ssh.as_mut() {
            ssh.use_system_ssh = true;
        }
        c
    };
    let open = |c: ConnectionConfig, env: SshEnv| async move {
        tokio::time::timeout(Duration::from_secs(30), tunnel::open(&c, None, &env))
            .await
            .expect("system ssh timed out")
    };
    // Unknown host: the same error, with the key from a probe; then trusted.
    let env = s.env();
    let e = ssh_error(open(system(s.key("id_plain")), env.clone()).await);
    let SshError::UnknownHost {
        host, port, key, ..
    } = e
    else {
        panic!("{e:?}")
    };
    tunnel::trust_host(env.known_hosts.as_deref().unwrap(), &host, port, &key).unwrap();
    // Key.
    let t = open(system(s.key("id_plain")), env.clone()).await.unwrap();
    query_through(&s, t.as_ref()).await;
    // Dropping the tunnel stops ssh and frees the port.
    let local = t.local_addr();
    drop(t);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(tokio::net::TcpStream::connect(local).await.is_err());
    // Agent.
    let agent = Agent::start(
        &s.dir.join("sys-agent.sock"),
        Some(&s.keys.join("id_agent")),
    );
    let with_agent = SshEnv {
        agent: Some(agent.socket.clone()),
        ..env.clone()
    };
    let t = open(system(SshAuth::Agent), with_agent).await.unwrap();
    query_through(&s, t.as_ref()).await;
    drop(t);
    // Refusals: a key the server doesn't take, an encrypted key (no prompt
    // in batch mode), a password.
    let stranger = s.dir.join("sys-stranger");
    assert!(
        Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&stranger)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        ssh_error(open(system(SshAuth::Key { path: stranger }), env.clone()).await),
        SshError::Auth
    );
    assert_eq!(
        ssh_error(open(system(s.key("id_enc")), env.clone()).await),
        SshError::Auth
    );
    // A host that doesn't resolve: a readable error at once, not a hang.
    let mut bad = system(s.key("id_plain"));
    if let Some(ssh) = bad.ssh.as_mut() {
        ssh.host = "no-such-host.invalid".into();
    }
    let started = std::time::Instant::now();
    assert!(matches!(
        ssh_error(open(bad, env.clone()).await),
        SshError::Other(m) if m.starts_with("ssh: Could not resolve hostname no-such-host.invalid")
    ));
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(matches!(
        ssh_error(open(system(SshAuth::Password), env.clone()).await),
        SshError::Other(m) if m.contains("can't use a password")
    ));
    // Changed key: another key recorded for the host.
    let recorded = std::fs::read_to_string(env.known_hosts.as_ref().unwrap()).unwrap();
    let host_field = recorded.split_whitespace().next().unwrap();
    let other_key = std::fs::read_to_string(s.keys.join("id_plain.pub")).unwrap();
    let other_key = other_key.split_whitespace().nth(1).unwrap();
    let changed = s.dir.join("sys_changed_known_hosts");
    std::fs::write(&changed, format!("{host_field} ssh-ed25519 {other_key}\n")).unwrap();
    let changed_env = SshEnv {
        known_hosts: Some(changed),
        ..env.clone()
    };
    let e = ssh_error(open(system(s.key("id_plain")), changed_env).await);
    assert!(
        matches!(&e, SshError::HostKeyChanged { fingerprint, .. } if fingerprint.starts_with("SHA256:")),
        "{e:?}"
    );
}
