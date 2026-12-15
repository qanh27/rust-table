//! SSH tunnels with russh (ADR-004, Spike D3): a free local port whose
//! connections are forwarded through the SSH server (`direct-tcpip`) to the
//! database's host and port. The driver then connects to the local port
//! (and TLS still checks the database's own name, see `tls.rs`).
//!
//! Host keys are checked against our own known_hosts file and the user's
//! `~/.ssh/known_hosts`, which we read but never write. A key found in
//! neither fails with [`SshError::UnknownHost`] (the UI shows the
//! fingerprint and, if the user trusts it, calls [`trust_host`]); a different
//! key recorded for the host fails with [`SshError::HostKeyChanged`], always.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rt_core::{ConnectionConfig, DbError, Endpoint, Secret, SshAuth, SshError};

use crate::{ssh_config, system_ssh};
use russh::client::{self, Handle};
use russh::keys::{self, HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// An open tunnel. Dropping it closes the local port and the SSH connection.
pub trait Tunnel: Send + Sync {
    /// Where to connect instead of the database's own address.
    fn local_addr(&self) -> SocketAddr;

    /// False once the SSH connection (or the `ssh` process) has ended, as
    /// after the Mac slept: a new session needs a new tunnel.
    fn is_alive(&self) -> bool;
}

/// Where host keys and the agent are: set once by the app.
#[derive(Debug, Clone, Default)]
pub struct SshEnv {
    /// Ours (in Application Support): read, and written by [`trust_host`].
    pub known_hosts: Option<PathBuf>,
    /// The user's `~/.ssh/known_hosts`: read only.
    pub user_known_hosts: Option<PathBuf>,
    /// The agent's socket (`SSH_AUTH_SOCK`).
    pub agent: Option<PathBuf>,
    /// `~/.ssh/config`: host aliases and jump hosts (read only).
    pub config: Option<PathBuf>,
    /// The home folder, for `~` in the config's paths.
    pub home: Option<PathBuf>,
    /// The local user name: a hop's user when nothing names one.
    pub user: String,
}

impl SshEnv {
    /// `known_hosts` (ours), `~/.ssh/known_hosts`, `$SSH_AUTH_SOCK` and `~/.ssh/config`.
    /// The process environment is read here only (review 2026-12-15:
    /// `hops` read `HOME` and `USER` itself, out of tests' reach).
    pub fn from_system(known_hosts: PathBuf) -> SshEnv {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        SshEnv {
            known_hosts: Some(known_hosts),
            user_known_hosts: home.as_ref().map(|h| h.join(".ssh/known_hosts")),
            agent: std::env::var_os("SSH_AUTH_SOCK").map(PathBuf::from),
            config: home.as_ref().map(|h| h.join(".ssh/config")),
            home,
            user: std::env::var("USER").unwrap_or_default(),
        }
    }
}

/// Records `key` (OpenSSH form, from [`SshError::UnknownHost`]) for
/// `host:port` in our known_hosts file, after the user trusted it.
pub fn trust_host(known_hosts: &Path, host: &str, port: u16, key: &str) -> Result<(), DbError> {
    let key = PublicKey::from_openssh(key).map_err(|e| other(format!("not a public key: {e}")))?;
    keys::known_hosts::learn_known_hosts_path(host, port, &key, known_hosts)
        .map_err(|e| other(format!("can't write {}: {e}", known_hosts.display())))
}

/// Opens a tunnel to `cfg.endpoint` through `cfg.ssh`; `secret` is the SSH
/// password or key passphrase.
pub async fn open(
    cfg: &ConnectionConfig,
    secret: Option<&Secret>,
    env: &SshEnv,
) -> Result<Box<dyn Tunnel>, DbError> {
    let ssh = cfg
        .ssh
        .as_ref()
        .ok_or_else(|| other("the connection has no SSH settings".into()))?;
    let (db_host, db_port) = match &cfg.endpoint {
        Endpoint::Tcp { host, port } => (host.clone(), *port),
        _ => {
            return Err(other(
                "an SSH tunnel needs the database's host and port".into(),
            ));
        }
    };
    if ssh.use_system_ssh {
        return system_ssh::open(ssh, &db_host, db_port, env).await;
    }
    let hops = hops(ssh, env)?;
    let handles = tokio::time::timeout(CONNECT_TIMEOUT, chain(&hops, secret, env))
        .await
        .map_err(|_| other(format!("{}:{} timed out", ssh.host, ssh.port)))??;
    let handle = handles
        .last()
        .cloned()
        .ok_or_else(|| other("no SSH host to connect to".into()))?;

    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| other(format!("no free local port: {e}")))?;
    let local = listener
        .local_addr()
        .map_err(|e| other(format!("no free local port: {e}")))?;
    let forwarder = handle;
    let accept = tokio::spawn(async move {
        while let Ok((mut socket, peer)) = listener.accept().await {
            let channel = forwarder
                .channel_open_direct_tcpip(
                    db_host.clone(),
                    u32::from(db_port),
                    peer.ip().to_string(),
                    u32::from(peer.port()),
                )
                .await;
            // A refused channel closes the socket: the driver reports it.
            let Ok(channel) = channel else {
                continue;
            };
            tokio::spawn(async move {
                let mut stream = channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
            });
        }
    });
    Ok(Box::new(SshTunnel {
        local,
        accept,
        handles,
    }))
}

struct SshTunnel {
    local: SocketAddr,
    accept: JoinHandle<()>,
    /// Every hop, first to last: each SSH connection ends when its handle
    /// drops (a jump host's carries the next one).
    handles: Vec<Arc<Handle<HostCheck>>>,
}

impl Tunnel for SshTunnel {
    fn local_addr(&self) -> SocketAddr {
        self.local
    }

    fn is_alive(&self) -> bool {
        // The last hop carries the forwards; any hop before it ending ends it.
        self.handles.iter().all(|h| !h.is_closed())
    }
}

impl Drop for SshTunnel {
    fn drop(&mut self) {
        // Frees the port; open forwards end with the connection.
        self.accept.abort();
    }
}

pub(crate) fn other(message: String) -> DbError {
    DbError::Ssh(SshError::Other(message))
}

/// One SSH server on the way: jump hosts first, the profile's host last.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hop {
    host: String,
    port: u16,
    user: String,
    /// The profile's method for the last hop; jump hosts use `Agent`, which
    /// tries the config's IdentityFile keys first.
    auth: SshAuth,
    identity_files: Vec<PathBuf>,
    last: bool,
}

/// The hops to `ssh.host`, through `~/.ssh/config` (`SshEnv::config`): the
/// alias's HostName, User and Port fill what the profile leaves at its
/// default (empty user, port 22), and its ProxyJump adds jump hosts, each
/// resolved through the config too.
fn hops(ssh: &rt_core::SshConfig, env: &SshEnv) -> Result<Vec<Hop>, DbError> {
    let text = env
        .config
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let home = env.home.as_deref();
    let local_user = env.user.clone();
    let target = ssh_config::resolve(&text, &ssh.host, home);
    let mut hops = Vec::new();
    jumps(&text, &target.proxy_jump, home, &local_user, 0, &mut hops)?;
    hops.push(Hop {
        host: target.hostname.unwrap_or_else(|| ssh.host.clone()),
        port: if ssh.port != 22 {
            ssh.port
        } else {
            target.port.unwrap_or(22)
        },
        user: if ssh.user.is_empty() {
            target.user.unwrap_or(local_user)
        } else {
            ssh.user.clone()
        },
        auth: ssh.auth.clone(),
        identity_files: target.identity_files,
        last: true,
    });
    Ok(hops)
}

fn jumps(
    text: &str,
    specs: &[String],
    home: Option<&Path>,
    local_user: &str,
    depth: usize,
    out: &mut Vec<Hop>,
) -> Result<(), DbError> {
    if depth > 4 {
        return Err(other(
            "ProxyJump goes more than 5 hosts deep (a loop?)".into(),
        ));
    }
    for spec in specs {
        let (user, alias, port) = ssh_config::parse_jump(spec);
        let e = ssh_config::resolve(text, &alias, home);
        jumps(text, &e.proxy_jump, home, local_user, depth + 1, out)?;
        out.push(Hop {
            host: e.hostname.unwrap_or(alias),
            port: port.or(e.port).unwrap_or(22),
            user: user.or(e.user).unwrap_or_else(|| local_user.to_string()),
            auth: SshAuth::Agent,
            identity_files: e.identity_files,
            last: false,
        });
    }
    Ok(())
}

/// Connects to the profile's host (as `~/.ssh/config` resolves it, directly)
/// only to check its key: how system ssh's refusal gets a fingerprint.
pub(crate) async fn probe_host_key(ssh: &rt_core::SshConfig, env: &SshEnv) -> Result<(), DbError> {
    let hops = hops(ssh, env)?;
    let target = hops
        .last()
        .ok_or_else(|| other("no SSH host to connect to".into()))?;
    tokio::time::timeout(
        CONNECT_TIMEOUT,
        connect(&target.host, target.port, env, None),
    )
    .await
    .map_err(|_| other(format!("{}:{} timed out", target.host, target.port)))??;
    Ok(())
}

/// Connects and authenticates each hop, the next through the previous
/// one's `direct-tcpip` channel.
async fn chain(
    hops: &[Hop],
    secret: Option<&Secret>,
    env: &SshEnv,
) -> Result<Vec<Arc<Handle<HostCheck>>>, DbError> {
    let mut handles: Vec<Arc<Handle<HostCheck>>> = Vec::new();
    for hop in hops {
        let mut handle = connect(&hop.host, hop.port, env, handles.last()).await?;
        let secret = if hop.last { secret } else { None };
        authenticate(&mut handle, hop, secret, env).await?;
        handles.push(Arc::new(handle));
    }
    Ok(handles)
}

async fn connect(
    host: &str,
    port: u16,
    env: &SshEnv,
    via: Option<&Arc<Handle<HostCheck>>>,
) -> Result<Handle<HostCheck>, DbError> {
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        ..Default::default()
    });
    let verdict = Arc::new(Mutex::new(None));
    let check = HostCheck {
        host: host.to_string(),
        port,
        files: [env.known_hosts.clone(), env.user_known_hosts.clone()]
            .into_iter()
            .flatten()
            .collect(),
        verdict: verdict.clone(),
    };
    let connected = match via {
        None => client::connect(config, (host, port), check).await,
        Some(jump) => {
            let channel = jump
                .channel_open_direct_tcpip(host, u32::from(port), "127.0.0.1", 0)
                .await
                .map_err(|e| other(format!("the jump host can't reach {host}:{port}: {e}")))?;
            client::connect_stream(config, channel.into_stream(), check).await
        }
    };
    match connected {
        Ok(handle) => Ok(handle),
        Err(e) => {
            // A refused host key says why through the verdict.
            let refused = verdict.lock().ok().and_then(|mut v| v.take());
            Err(DbError::Ssh(refused.unwrap_or_else(|| {
                SshError::Other(format!("{host}:{port}: {e}"))
            })))
        }
    }
}

async fn authenticate(
    handle: &mut Handle<HostCheck>,
    hop: &Hop,
    secret: Option<&Secret>,
    env: &SshEnv,
) -> Result<(), DbError> {
    let user = hop.user.as_str();
    let failed = |e: russh::Error| other(format!("authentication: {e}"));
    let ok = match &hop.auth {
        SshAuth::Password => {
            let password = secret.ok_or(DbError::Ssh(SshError::Auth))?;
            handle
                .authenticate_password(user, password.expose())
                .await
                .map_err(failed)?
                .success()
        }
        SshAuth::Key { path } => {
            let key = keys::load_secret_key(path, secret.map(Secret::expose)).map_err(|e| {
                match e {
                    // Encrypted keys fail with a generic error on a wrong passphrase.
                    keys::Error::KeyIsEncrypted => DbError::Ssh(SshError::Passphrase),
                    _ if secret.is_some() => DbError::Ssh(SshError::Passphrase),
                    _ => other(format!("can't read the key {}: {e}", path.display())),
                }
            })?;
            let hash = rsa_hash(handle, &key.public_key().clone()).await?;
            handle
                .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                .await
                .map_err(failed)?
                .success()
        }
        SshAuth::Agent => {
            // As `ssh` does: the config's IdentityFile keys (unencrypted), then the agent.
            for path in &hop.identity_files {
                let Ok(key) = keys::load_secret_key(path, None) else {
                    continue;
                };
                let hash = rsa_hash(handle, key.public_key()).await?;
                if handle
                    .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                    .await
                    .map_err(failed)?
                    .success()
                {
                    return Ok(());
                }
            }
            let socket = env.agent.as_ref().ok_or_else(|| {
                if hop.identity_files.is_empty() {
                    other("no SSH agent is running (SSH_AUTH_SOCK is not set)".into())
                } else {
                    DbError::Ssh(SshError::Auth)
                }
            })?;
            let mut agent = keys::agent::client::AgentClient::connect_uds(socket)
                .await
                .map_err(|e| other(format!("can't reach the SSH agent: {e}")))?;
            let identities = agent
                .request_identities()
                .await
                .map_err(|e| other(format!("the SSH agent: {e}")))?;
            let mut ok = false;
            for id in identities {
                let keys::agent::AgentIdentity::PublicKey { key, .. } = id else {
                    continue;
                };
                let hash = rsa_hash(handle, &key).await?;
                // A key the agent can't sign with: try the next.
                if let Ok(r) = handle
                    .authenticate_publickey_with(user, key, hash, &mut agent)
                    .await
                    && r.success()
                {
                    ok = true;
                    break;
                }
            }
            ok
        }
    };
    if ok {
        Ok(())
    } else {
        Err(DbError::Ssh(SshError::Auth))
    }
}

/// RSA keys sign with the best hash the server takes; other keys need none.
async fn rsa_hash(handle: &Handle<HostCheck>, key: &PublicKey) -> Result<Option<HashAlg>, DbError> {
    if key.algorithm().is_rsa() {
        let best = handle
            .best_supported_rsa_hash()
            .await
            .map_err(|e| other(format!("negotiating the RSA hash: {e}")))?;
        return Ok(best.flatten());
    }
    Ok(None)
}

/// The host-key check: accepted when one file records this key; refused,
/// with the reason kept in `verdict`, otherwise.
struct HostCheck {
    host: String,
    port: u16,
    files: Vec<PathBuf>,
    verdict: Arc<Mutex<Option<SshError>>>,
}

impl client::Handler for HostCheck {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // Host certificates aren't supported yet: refused like an unknown key.
        let key = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key,
            PublicKeyOrCertificate::Certificate(_) => {
                self.refuse(SshError::Other("host certificates aren't supported".into()));
                return Ok(false);
            }
        };
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        let known = match recorded(&self.host, self.port, key, &self.files) {
            Recorded::Changed => {
                self.refuse(SshError::HostKeyChanged {
                    host: self.host.clone(),
                    port: self.port,
                    fingerprint,
                });
                return Ok(false);
            }
            Recorded::Known => true,
            Recorded::Unknown => false,
        };
        if !known {
            self.refuse(SshError::UnknownHost {
                host: self.host.clone(),
                port: self.port,
                fingerprint,
                key: key.to_openssh().unwrap_or_default(),
            });
        }
        Ok(known)
    }
}

/// Whether `key` is recorded for `host:port` in `files`. Any other key
/// recorded for it, of any type, is a changed key, never a new host: a
/// server offering an RSA key where an Ed25519 one is known is refused as
/// one offering another Ed25519 key is (review 2026-12-08). So is a
/// recorded line that can't be read.
fn recorded(host: &str, port: u16, key: &PublicKey, files: &[PathBuf]) -> Recorded {
    // A server has a key of each type: another type's key on record is a
    // change only when this key isn't. Another key of this type, in any
    // file, is always one (as OpenSSH refuses it).
    let (mut known, mut same_type, mut other_type) = (false, false, false);
    for file in files {
        let Ok(keys) = keys::known_hosts::known_host_keys_path(host, port, file) else {
            return Recorded::Changed;
        };
        for (_, on_record) in keys {
            if on_record == *key {
                known = true;
            } else if on_record.algorithm() == key.algorithm() {
                same_type = true;
            } else {
                other_type = true;
            }
        }
    }
    match (known, same_type, other_type) {
        (_, true, _) => Recorded::Changed,
        (true, false, _) => Recorded::Known,
        (false, false, true) => Recorded::Changed,
        (false, false, false) => Recorded::Unknown,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Recorded {
    Known,
    Unknown,
    Changed,
}

impl HostCheck {
    fn refuse(&self, why: SshError) {
        if let Ok(mut v) = self.verdict.lock() {
            *v = Some(why);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Throwaway keys made for this test; nothing holds their private halves.
    const ED_A: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFwejl++v06+diU0wxbgX5UAz0pkOc+WpPU1gKd2VxZx";
    const ED_B: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINkQJQATqdfh3mEyhWo9e+w+mVLHHYA6ujDgCAlohrPz";
    const ECDSA: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBNRfAorM6Yf457/QPhNpUTKxcYCfkom9LYa5e3vp2huNAtP+MUyakf0WvbcvjsNKryvM9fwy4MTwRiYYwXA0Img=";

    /// Review 2026-12-08: another key on record for the host, of any type,
    /// is a changed key; a key recorded in either file is known.
    #[test]
    fn another_recorded_key_is_a_change() {
        let dir = std::env::temp_dir().join(format!("rt-known-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ours = dir.join("ours");
        let user = dir.join("user");
        std::fs::write(
            &ours,
            format!("[db.example]:2222 {ED_A}\nother.example {ED_B}\n"),
        )
        .unwrap();
        std::fs::write(&user, format!("[db.example]:2222 {ECDSA}\n")).unwrap();
        let files = [ours.clone(), dir.join("missing"), user.clone()];
        let key = |k: &str| PublicKey::from_openssh(k).unwrap();
        let at = |k: &str, files: &[PathBuf]| recorded("db.example", 2222, &key(k), files);
        assert_eq!(at(ED_A, &files), Recorded::Known);
        assert_eq!(at(ECDSA, &files), Recorded::Known);
        // Same type, other key: changed, as before, even with the right key
        // in another file.
        assert_eq!(at(ED_B, &files[..2]), Recorded::Changed);
        std::fs::write(dir.join("missing"), format!("[db.example]:2222 {ED_B}\n")).unwrap();
        assert_eq!(at(ED_A, &files), Recorded::Changed);
        std::fs::remove_file(dir.join("missing")).unwrap();
        // Another type than the one recorded: changed too, not a new host.
        assert_eq!(at(ECDSA, &files[..2]), Recorded::Changed);
        assert_eq!(at(ED_A, &files[2..]), Recorded::Changed);
        // Nothing recorded for the host.
        assert_eq!(
            recorded("new.example", 22, &key(ED_A), &files),
            Recorded::Unknown
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
