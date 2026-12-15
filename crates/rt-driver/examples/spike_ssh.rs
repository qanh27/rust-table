//! Spike D3 (M0-22), SSH tunnels with russh: host key check against a known_hosts
//! file, auth by password, key, encrypted key and agent, then a Postgres
//! connection (and its cancel) through a local forwarded port. Needs the compose
//! `ssh` service and the keys described in docs/driver-notes.md (dev/ssh/).
//! Run with SSH_AUTH_SOCK pointing at an agent that holds dev/ssh/id_agent.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use russh::client::{self, Handle};
use russh::keys::PublicKeyOrCertificate;
use russh::keys::{self, PrivateKeyWithHashAlg};

const HOST: &str = "127.0.0.1";
const PORT: u16 = 2222;

#[derive(Clone, Copy, Debug, PartialEq)]
enum HostKeyPolicy {
    /// Accept only a key recorded in known_hosts.
    Strict,
    /// Trust on first use: record an unknown key (the app asks the user first).
    Learn,
}

struct Client {
    known_hosts: PathBuf,
    policy: HostKeyPolicy,
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            return Ok(false);
        };
        match keys::check_known_hosts_path(HOST, PORT, key, &self.known_hosts) {
            Ok(true) => Ok(true),
            Ok(false) if self.policy == HostKeyPolicy::Learn => {
                keys::known_hosts::learn_known_hosts_path(HOST, PORT, key, &self.known_hosts)?;
                Ok(true)
            }
            Ok(false) => Ok(false),
            // A different key is recorded for this host: never accept, whatever the policy.
            Err(err) => {
                println!("   host key check: {err}");
                Ok(false)
            }
        }
    }
}

async fn session(
    known_hosts: &Path,
    policy: HostKeyPolicy,
) -> Result<Handle<Client>, russh::Error> {
    let config = Arc::new(client::Config::default());
    let handler = Client {
        known_hosts: known_hosts.to_path_buf(),
        policy,
    };
    client::connect(config, (HOST, PORT), handler).await
}

fn verdict(ok: bool, good: &str, bad: &str) -> String {
    if ok {
        good.to_string()
    } else {
        bad.to_string()
    }
}

#[tokio::main]
async fn main() {
    let dir = PathBuf::from("dev/ssh");
    let known_hosts = dir.join("known_hosts");
    let _ = std::fs::remove_file(&known_hosts);

    // 1. Host key policy.
    let strict = session(&known_hosts, HostKeyPolicy::Strict).await;
    println!(
        "1. unknown host, strict: {}",
        verdict(strict.is_err(), "refused", "ACCEPTED (bad)")
    );
    let t = Instant::now();
    let learned = session(&known_hosts, HostKeyPolicy::Learn).await;
    let lines = std::fs::read_to_string(&known_hosts)
        .unwrap_or_default()
        .lines()
        .count();
    println!(
        "1. unknown host, learn: {} in {:.0} ms; known_hosts has {lines} line(s)",
        verdict(learned.is_ok(), "accepted and recorded", "failed"),
        t.elapsed().as_secs_f64() * 1000.0
    );
    let again = session(&known_hosts, HostKeyPolicy::Strict).await;
    println!(
        "1. known host, strict: {}",
        verdict(again.is_ok(), "accepted", "refused (bad)")
    );
    // Record a different key for the same host: must be refused even when learning.
    let good = std::fs::read_to_string(&known_hosts).unwrap();
    let other = std::fs::read_to_string(dir.join("id_plain.pub")).unwrap();
    let fake_key = other.split_whitespace().nth(1).unwrap();
    let host_field = good.split_whitespace().next().unwrap();
    std::fs::write(
        &known_hosts,
        format!("{host_field} ssh-ed25519 {fake_key}\n"),
    )
    .unwrap();
    let changed = session(&known_hosts, HostKeyPolicy::Learn).await;
    println!(
        "1. changed host key, learn policy: {}",
        verdict(changed.is_err(), "refused", "ACCEPTED (bad)")
    );
    std::fs::write(&known_hosts, good).unwrap();

    // 2. Auth methods.
    let mut h = session(&known_hosts, HostKeyPolicy::Strict).await.unwrap();
    println!(
        "2. password: {}",
        h.authenticate_password("rt", "rt").await.unwrap().success()
    );
    let mut h2 = session(&known_hosts, HostKeyPolicy::Strict).await.unwrap();
    let key = keys::load_secret_key(dir.join("id_plain"), None).unwrap();
    let ok = h2
        .authenticate_publickey("rt", PrivateKeyWithHashAlg::new(Arc::new(key), None))
        .await
        .unwrap();
    println!("2. key: {}", ok.success());
    let wrong = keys::load_secret_key(dir.join("id_enc"), Some("wrong"))
        .map(|_| ())
        .map_err(|e| e.to_string());
    println!("2. encrypted key, wrong passphrase: {wrong:?}");
    let mut h3 = session(&known_hosts, HostKeyPolicy::Strict).await.unwrap();
    let key = keys::load_secret_key(dir.join("id_enc"), Some("spike pass")).unwrap();
    let ok = h3
        .authenticate_publickey("rt", PrivateKeyWithHashAlg::new(Arc::new(key), None))
        .await
        .unwrap();
    println!("2. encrypted key: {}", ok.success());
    match keys::agent::client::AgentClient::connect_env().await {
        Ok(mut agent) => {
            let mut ok = false;
            for id in agent.request_identities().await.unwrap() {
                let keys::agent::AgentIdentity::PublicKey { key, .. } = id else {
                    continue;
                };
                let mut h4 = session(&known_hosts, HostKeyPolicy::Strict).await.unwrap();
                if h4
                    .authenticate_publickey_with("rt", key, None, &mut agent)
                    .await
                    .unwrap()
                    .success()
                {
                    ok = true;
                    break;
                }
            }
            println!("2. agent: {ok}");
        }
        Err(e) => println!("2. agent: no agent ({e})"),
    }

    // 3. Tunnel: local port -> ssh -> pg17:5432 inside the compose network.
    let handle = Arc::new(h);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = listener.local_addr().unwrap();
    let fwd = handle.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, peer)) = listener.accept().await {
            let channel = fwd
                .channel_open_direct_tcpip(
                    "pg17",
                    5432,
                    peer.ip().to_string(),
                    u32::from(peer.port()),
                )
                .await
                .unwrap();
            tokio::spawn(async move {
                let mut stream = channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
            });
        }
    });
    let t = Instant::now();
    let url = format!(
        "host=127.0.0.1 port={} user=rt password=rt dbname=postgres",
        local.port()
    );
    let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    let addr: String = client
        .query_one("SELECT inet_server_addr()::text", &[])
        .await
        .unwrap()
        .get(0);
    println!(
        "3. tunnel: connected through {local} in {:.0} ms; server address seen inside: {addr}",
        t.elapsed().as_secs_f64() * 1000.0
    );
    // Cancel goes to the same address, so through the tunnel.
    let token = client.cancel_token();
    let canceller = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        token.cancel_query(tokio_postgres::NoTls).await
    });
    let t = Instant::now();
    let res = client.simple_query("SELECT pg_sleep(60)").await;
    println!(
        "3. cancel through tunnel: ended {:.0} ms after start, SQLSTATE {:?}, cancel call {:?}",
        t.elapsed().as_secs_f64() * 1000.0,
        res.err()
            .and_then(|e| e.code().map(|c| c.code().to_string())),
        canceller
            .await
            .unwrap()
            .map(|_| "ok")
            .map_err(|e| e.to_string())
    );
    let t = Instant::now();
    let n = client
        .simple_query("SELECT g, md5(g::text) FROM generate_series(1, 100000) g")
        .await
        .unwrap()
        .len();
    println!(
        "3. 100k rows through the tunnel: {n} messages in {:.0} ms",
        t.elapsed().as_secs_f64() * 1000.0
    );
}
