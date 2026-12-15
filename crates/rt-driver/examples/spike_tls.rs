//! Spike D3 (M0-22), TLS: one rustls stack (ring) for Postgres and MySQL, verifying
//! the server against a CA we generate. Steps:
//!   cargo run -p rt-driver --example spike_tls -- gen dev/tls
//!   dev/tls-up.sh
//!   cargo run -p rt-driver --example spike_tls -- check dev/tls
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use mysql_async::prelude::Queryable;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair};
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;

fn generate(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let make_ca = |name: &str| {
        let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
        p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        p.distinguished_name.push(DnType::CommonName, name);
        CertifiedIssuer::self_signed(p, KeyPair::generate().unwrap()).unwrap()
    };
    let ca = make_ca("rust-table test CA");
    let other = make_ca("some other CA");
    let mut sp = CertificateParams::new(vec!["localhost".into(), "127.0.0.1".into()]).unwrap();
    sp.distinguished_name.push(DnType::CommonName, "localhost");
    let server_key = KeyPair::generate().unwrap();
    let server = sp.signed_by(&server_key, &ca).unwrap();
    std::fs::write(dir.join("ca.crt"), ca.pem()).unwrap();
    std::fs::write(dir.join("other-ca.crt"), other.pem()).unwrap();
    std::fs::write(dir.join("server.crt"), server.pem()).unwrap();
    std::fs::write(dir.join("server.key"), server_key.serialize_pem()).unwrap();
    println!(
        "wrote ca.crt, other-ca.crt, server.crt, server.key to {}",
        dir.display()
    );
}

fn rustls_config(ca_pem: &Path) -> rustls::ClientConfig {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(ca_pem).unwrap() {
        roots.add(cert.unwrap()).unwrap();
    }
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

async fn check_pg(url: &str, ca: &Path) -> Result<String, String> {
    let tls = tokio_postgres_rustls::MakeRustlsConnect::new(rustls_config(ca));
    let t = Instant::now();
    let (client, conn) = tokio_postgres::connect(url, tls).await.map_err(|e| {
        format!(
            "{e} ({:?})",
            std::error::Error::source(&e).map(|s| s.to_string())
        )
    })?;
    tokio::spawn(conn);
    let row = client
        .query_one(
            "SELECT ssl::text, version FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
            &[],
        )
        .await
        .map_err(|e| e.to_string())?;
    let (ssl, version): (String, String) = (row.get(0), row.get(1));
    Ok(format!(
        "ssl={ssl} {version} in {:.0} ms",
        t.elapsed().as_secs_f64() * 1000.0
    ))
}

async fn check_mysql(url: &str, ca: &Path) -> Result<String, String> {
    let ssl = mysql_async::SslOpts::default()
        .with_root_certs(vec![ca.to_path_buf().into()])
        .with_disable_built_in_roots(true);
    let opts = mysql_async::OptsBuilder::from_opts(mysql_async::Opts::from_url(url).unwrap())
        .ssl_opts(ssl);
    let t = Instant::now();
    let mut conn = mysql_async::Conn::new(opts)
        .await
        .map_err(|e| e.to_string())?;
    let cipher: Option<(String, String)> = conn
        .query_first("SHOW SESSION STATUS LIKE 'Ssl_version'")
        .await
        .map_err(|e| e.to_string())?;
    conn.disconnect().await.ok();
    Ok(format!(
        "{cipher:?} in {:.0} ms",
        t.elapsed().as_secs_f64() * 1000.0
    ))
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = Path::new(args.get(2).map(String::as_str).unwrap_or("dev/tls"));
    match args.get(1).map(String::as_str) {
        Some("gen") => generate(dir),
        Some("check") => {
            let pg =
                "host=127.0.0.1 port=54399 user=rt password=rt dbname=postgres sslmode=require";
            let my = "mysql://root:rt@127.0.0.1:33099";
            println!(
                "postgres, right CA: {:?}",
                check_pg(pg, &dir.join("ca.crt")).await
            );
            println!(
                "postgres, wrong CA: {:?}",
                check_pg(pg, &dir.join("other-ca.crt")).await
            );
            println!(
                "postgres via name localhost: {:?}",
                check_pg(&pg.replace("127.0.0.1", "localhost"), &dir.join("ca.crt")).await
            );
            println!(
                "mysql, right CA: {:?}",
                check_mysql(my, &dir.join("ca.crt")).await
            );
            println!(
                "mysql, wrong CA: {:?}",
                check_mysql(my, &dir.join("other-ca.crt")).await
            );
        }
        _ => println!("usage: spike_tls gen|check <dir>"),
    }
}
