//! "Use system ssh" (M1-34): `ssh -N -L 127.0.0.1:<free port>:<db host>:<db port>`
//! for setups russh can't do (hardware keys, `Include`, `Match`, Kerberos).
//! Batch mode only: keys come from the agent or unencrypted key files, never
//! a prompt. Host keys are checked strictly against our known_hosts and the
//! user's; an unknown one is reported like the russh path's (the fingerprint
//! comes from a russh probe), so the UI flow is the same.

use std::net::SocketAddr;
use std::process::Stdio;
use std::time::Duration;

use rt_core::{DbError, SshAuth, SshConfig, SshError};
use tokio::io::AsyncBufReadExt;
use tokio::process::{Child, Command};

use crate::tunnel::{SshEnv, Tunnel, other};

const WAIT: Duration = Duration::from_secs(20);

pub(crate) async fn open(
    ssh: &SshConfig,
    db_host: &str,
    db_port: u16,
    env: &SshEnv,
) -> Result<Box<dyn Tunnel>, DbError> {
    if ssh.auth == SshAuth::Password {
        return Err(other(
            "system ssh can't use a password: choose a key or the agent".into(),
        ));
    }
    // A free port: bound, then given to ssh. If something takes it first,
    // ExitOnForwardFailure makes ssh exit and we say so. The tunnel is open
    // when ssh itself says it listens there (`-v`), not when something
    // answers on the port: another process could (review 2026-12-08).
    let local = std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|l| l.local_addr())
        .map_err(|e| other(format!("no free local port: {e}")))?;
    let mut cmd = Command::new("ssh");
    cmd.arg("-N")
        .arg("-v")
        .arg("-L")
        .arg(format!("127.0.0.1:{}:{db_host}:{db_port}", local.port()))
        .args(["-o", "BatchMode=yes", "-o", "ExitOnForwardFailure=yes"])
        .args(["-o", "StrictHostKeyChecking=yes", "-o", "ConnectTimeout=15"])
        .args(["-o", "ServerAliveInterval=30"]);
    let known: Vec<String> = [&env.known_hosts, &env.user_known_hosts]
        .into_iter()
        .flatten()
        .map(|p| format!("\"{}\"", p.display()))
        .collect();
    if !known.is_empty() {
        cmd.arg("-o")
            .arg(format!("UserKnownHostsFile={}", known.join(" ")));
    }
    // Only the config SshEnv names (none: `-F none`, not the user's).
    match env.config.as_ref().filter(|c| c.exists()) {
        Some(config) => cmd.arg("-F").arg(config),
        None => cmd.args(["-F", "none"]),
    };
    if ssh.port != 22 {
        cmd.arg("-p").arg(ssh.port.to_string());
    }
    if !ssh.user.is_empty() {
        cmd.arg("-l").arg(&ssh.user);
    }
    if let SshAuth::Key { path } = &ssh.auth {
        cmd.arg("-i").arg(path).args(["-o", "IdentitiesOnly=yes"]);
    }
    match &env.agent {
        Some(agent) => cmd.env("SSH_AUTH_SOCK", agent),
        None => cmd.env_remove("SSH_AUTH_SOCK"),
    };
    // `--` so a host can't be read as an option.
    cmd.arg("--").arg(&ssh.host);
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| other(format!("can't run ssh: {e}")))?;

    // ssh's stderr, a line at a time, read from now until it exits (left
    // unread, a full pipe would stop ssh and the tunnel with it). Its own
    // `debug1:` lines are kept out of what an error is read from.
    let (lines_tx, lines_rx) = async_channel::unbounded::<String>();
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                // Nobody waits once the tunnel is open: the lines are dropped.
                let _ = lines_tx.try_send(line);
            }
        });
    }
    let listening = format!(
        "Local forwarding listening on 127.0.0.1 port {}.",
        local.port()
    );
    let mut said = String::new();
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        match tokio::time::timeout_at(deadline, lines_rx.recv()).await {
            Ok(Ok(line)) => {
                if line.contains(&listening) {
                    lines_rx.close();
                    return Ok(Box::new(SystemTunnel {
                        local,
                        child: std::sync::Mutex::new(child),
                    }));
                }
                if !line.starts_with("debug") {
                    said.push_str(&line);
                    said.push('\n');
                }
            }
            // stderr closed: ssh has exited, or is about to.
            Ok(Err(_)) => {
                let status = child.wait().await.map_err(|e| other(format!("ssh: {e}")))?;
                return Err(exit_error(ssh, env, &said, status.code()).await);
            }
            Err(_) => {
                let _ = child.kill().await;
                return Err(other(format!(
                    "ssh to {} didn't open the tunnel within {} s",
                    ssh.host,
                    WAIT.as_secs()
                )));
            }
        }
    }
}

struct SystemTunnel {
    local: SocketAddr,
    /// Killed when the tunnel drops (`kill_on_drop`).
    child: std::sync::Mutex<Child>,
}

impl Tunnel for SystemTunnel {
    fn local_addr(&self) -> SocketAddr {
        self.local
    }

    fn is_alive(&self) -> bool {
        let mut child = self.child.lock().unwrap_or_else(|p| p.into_inner());
        matches!(child.try_wait(), Ok(None))
    }
}

/// ssh's last words, classified. Its stderr names hosts and options, never
/// passwords (batch mode never asks for one).
async fn exit_error(ssh: &SshConfig, env: &SshEnv, stderr: &str, code: Option<i32>) -> DbError {
    let text = stderr.trim();
    if text.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        let fingerprint = text
            .split_whitespace()
            .find(|w| w.starts_with("SHA256:"))
            .map(|w| w.trim_end_matches('.').to_string())
            .unwrap_or_default();
        return DbError::Ssh(SshError::HostKeyChanged {
            host: ssh.host.clone(),
            port: ssh.port,
            fingerprint,
        });
    }
    if text.contains("Host key verification failed") {
        // ssh doesn't print the key; a russh probe of the same host does.
        if let Err(
            e @ DbError::Ssh(SshError::UnknownHost { .. } | SshError::HostKeyChanged { .. }),
        ) = crate::tunnel::probe_host_key(ssh, env).await
        {
            return e;
        }
        return other(format!("ssh: the host key of {} isn't trusted", ssh.host));
    }
    if text.contains("Permission denied") {
        return DbError::Ssh(SshError::Auth);
    }
    let last = text.lines().last().unwrap_or("").trim();
    let last = last.strip_prefix("ssh: ").unwrap_or(last);
    let detail = if last.is_empty() {
        format!("exited with status {}", code.unwrap_or(-1))
    } else {
        last.to_string()
    };
    other(format!("ssh: {detail}"))
}
