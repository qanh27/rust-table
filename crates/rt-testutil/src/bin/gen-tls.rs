//! Certificates for the TLS tests (M1-08): `cargo run -p rt-testutil --bin gen-tls -- dev/tls`.
//! Writes:
//! - `ca.crt`: the test CA; `other-ca.crt`: an unrelated CA (wrong-CA case);
//! - `server.crt`/`.key`: signed by the CA for the name `localhost` only, so
//!   connecting to `127.0.0.1` is the wrong-host case;
//! - `expired.crt`/`.key`: signed by the CA for `localhost` and `127.0.0.1`,
//!   valid in 2000 only;
//! - `client.crt`/`.key`: a client certificate for the user `certuser`.
//!
//! Test material only: the keys are written unencrypted.

use std::path::Path;

use anyhow::{Context, Result};
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, date_time_ymd,
};

fn main() -> Result<()> {
    let dir = std::env::args().nth(1).context("usage: gen-tls <dir>")?;
    let dir = Path::new(&dir);
    std::fs::create_dir_all(dir)?;
    let ca = authority("rust-table test CA")?;
    let other = authority("some other CA")?;
    std::fs::write(dir.join("ca.crt"), ca.pem())?;
    std::fs::write(dir.join("other-ca.crt"), other.pem())?;

    let mut server = CertificateParams::new(vec!["localhost".to_string()])?;
    server
        .distinguished_name
        .push(DnType::CommonName, "localhost");
    write(dir, "server", server, &ca)?;

    let mut expired =
        CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()])?;
    expired
        .distinguished_name
        .push(DnType::CommonName, "localhost");
    expired.not_before = date_time_ymd(2000, 1, 1);
    expired.not_after = date_time_ymd(2001, 1, 1);
    write(dir, "expired", expired, &ca)?;

    let mut client = CertificateParams::new(Vec::<String>::new())?;
    client
        .distinguished_name
        .push(DnType::CommonName, "certuser");
    client.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    write(dir, "client", client, &ca)?;
    println!("wrote the TLS test certificates to {}", dir.display());
    Ok(())
}

fn authority(name: &str) -> Result<CertifiedIssuer<'static, KeyPair>> {
    let mut p = CertificateParams::new(Vec::<String>::new())?;
    p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    p.distinguished_name.push(DnType::CommonName, name);
    Ok(CertifiedIssuer::self_signed(p, KeyPair::generate()?)?)
}

fn write(
    dir: &Path,
    name: &str,
    params: CertificateParams,
    ca: &CertifiedIssuer<'static, KeyPair>,
) -> Result<()> {
    let key = KeyPair::generate()?;
    let cert = params.signed_by(&key, ca)?;
    std::fs::write(dir.join(format!("{name}.crt")), cert.pem())?;
    std::fs::write(dir.join(format!("{name}.key")), key.serialize_pem())?;
    Ok(())
}
