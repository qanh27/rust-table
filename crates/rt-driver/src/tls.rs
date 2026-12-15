//! TLS for Postgres and MySQL/MariaDB: one rustls stack (aws-lc-rs, ADR-005),
//! libpq's modes on both engines (MySQL's `ssl-mode` names in brackets):
//!
//! | Mode | TLS | Checks |
//! |---|---|---|
//! | `Disable` (DISABLED) | never | none |
//! | `Prefer` (PREFERRED) | if the server offers it | none |
//! | `Require` (REQUIRED) | always | none; with a CA file, the chain (as libpq does) |
//! | `VerifyCa` (VERIFY_CA) | always | the chain to the CA file; with the system's roots, the host name too |
//! | `VerifyFull` (VERIFY_IDENTITY) | always | the chain and the host name |
//!
//! The host name checked is the one the user typed, also through an SSH
//! tunnel (whose local address would never match). Roots are the CA file,
//! else the system's trusted roots (`rustls-native-certs`: `mysql_async`
//! takes root certificates, not a verifier, so both engines use the same
//! list; decision in docs/planning/02-tech-stack.md, 2026-12-07).

use std::path::Path;
use std::sync::{Arc, OnceLock};

use rt_core::{DbError, TlsConfig, TlsMode};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, SignatureScheme};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};

/// What a TLS connection checks about the server's certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verify {
    Nothing,
    Chain,
    ChainAndName,
}

/// `None` when the mode never uses TLS.
pub(crate) fn verify(tls: &TlsConfig) -> Option<Verify> {
    match tls.mode {
        TlsMode::Disable => None,
        TlsMode::Prefer => Some(Verify::Nothing),
        TlsMode::Require if tls.ca_file.is_some() => Some(Verify::Chain),
        TlsMode::Require => Some(Verify::Nothing),
        // The system's roots vouch for every public name: without the name
        // check any site's certificate would pass, so it is checked, as
        // libpq does for `sslrootcert=system` (review 2026-12-08).
        TlsMode::VerifyCa if tls.ca_file.is_none() => Some(Verify::ChainAndName),
        TlsMode::VerifyCa => Some(Verify::Chain),
        TlsMode::VerifyFull => Some(Verify::ChainAndName),
    }
}

/// The roots to trust that rustls can use: a system root it can't parse is
/// skipped, as browsers do; one in the CA file is an error.
fn usable_roots(tls: &TlsConfig) -> Result<Vec<CertificateDer<'static>>, DbError> {
    let mut usable = Vec::new();
    for cert in roots_for(tls)? {
        if rustls::RootCertStore::empty().add(cert.clone()).is_ok() {
            usable.push(cert);
        } else if tls.ca_file.is_some() {
            return Err(DbError::Tls(
                "the CA file has a certificate that can't be used".into(),
            ));
        }
    }
    Ok(usable)
}

/// The rustls client config for `tls` (Postgres), or `None` for `Disable`.
pub(crate) fn client_config(tls: &TlsConfig) -> Result<Option<ClientConfig>, DbError> {
    let Some(verify) = verify(tls) else {
        return Ok(None);
    };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let inner = match verify {
        Verify::Nothing => None,
        Verify::Chain | Verify::ChainAndName => {
            let mut roots = rustls::RootCertStore::empty();
            for cert in usable_roots(tls)? {
                // `usable_roots` kept only those `add` takes.
                let _ = roots.add(cert);
            }
            let v = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                .build()
                .map_err(|e| DbError::Tls(format!("no usable CA certificates: {e}")))?;
            Some(v)
        }
    };
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| DbError::Tls(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Verifier {
            inner,
            verify,
            provider,
        }));
    let config = match client_identity(tls)? {
        Some((cert, key)) => {
            let chain = pem_certs(cert)?;
            let key = PrivateKeyDer::from_pem_file(key).map_err(|e| {
                DbError::Tls(format!("can't read the client key {}: {e}", key.display()))
            })?;
            builder
                .with_client_auth_cert(chain, key)
                .map_err(|e| DbError::Tls(format!("the client certificate can't be used: {e}")))?
        }
        None => builder.with_no_client_auth(),
    };
    Ok(Some(config))
}

/// The CA file's certificates, or the system's trusted roots.
pub(crate) fn roots_for(tls: &TlsConfig) -> Result<Vec<CertificateDer<'static>>, DbError> {
    match &tls.ca_file {
        Some(path) => pem_certs(path),
        None => system_roots(),
    }
}

fn pem_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>, DbError> {
    let certs = CertificateDer::pem_file_iter(path)
        .and_then(|i| i.collect::<Result<Vec<_>, _>>())
        .map_err(|e| DbError::Tls(format!("can't read {}: {e}", path.display())))?;
    if certs.is_empty() {
        return Err(DbError::Tls(format!(
            "{} has no certificates",
            path.display()
        )));
    }
    Ok(certs)
}

/// Read once: the keychain query takes tens of milliseconds.
fn system_roots() -> Result<Vec<CertificateDer<'static>>, DbError> {
    static ROOTS: OnceLock<Vec<CertificateDer<'static>>> = OnceLock::new();
    let roots = ROOTS.get_or_init(|| rustls_native_certs::load_native_certs().certs);
    if roots.is_empty() {
        return Err(DbError::Tls(
            "no trusted root certificates found on this system; choose a CA file".into(),
        ));
    }
    Ok(roots.clone())
}

/// `mysql_async`'s options for `tls` (MySQL's `ssl-mode` from libpq's
/// modes), or `None` for `Disable`. `host` is the name the certificate must
/// match. `mysql_async` builds its own rustls config from these: the same
/// roots and checks as [`client_config`].
pub(crate) fn mysql_ssl_opts(
    tls: &TlsConfig,
    host: &str,
) -> Result<Option<mysql_async::SslOpts>, DbError> {
    let Some(verify) = verify(tls) else {
        return Ok(None);
    };
    let mut opts =
        mysql_async::SslOpts::default().with_danger_tls_hostname_override(Some(host.to_string()));
    opts = match verify {
        // No roots needed, but `mysql_async` won't build its verifier without
        // any: it keeps its built-in list.
        Verify::Nothing => opts.with_danger_accept_invalid_certs(true),
        Verify::Chain | Verify::ChainAndName => {
            // Only roots rustls takes: `mysql_async` fails on the first it
            // can't, so one odd system root stopped every MySQL connection
            // (review 2026-12-08).
            let roots = usable_roots(tls)?
                .into_iter()
                .map(|c| c.to_vec().into())
                .collect();
            opts.with_root_certs(roots)
                .with_disable_built_in_roots(true)
                .with_danger_skip_domain_validation(verify == Verify::Chain)
        }
    };
    Ok(Some(match client_identity(tls)? {
        Some((cert, key)) => opts.with_client_identity(Some(mysql_async::ClientIdentity::new(
            cert.to_path_buf().into(),
            key.to_path_buf().into(),
        ))),
        None => opts,
    }))
}

/// The client certificate and its key: both or neither.
fn client_identity(tls: &TlsConfig) -> Result<Option<(&Path, &Path)>, DbError> {
    match (&tls.client_cert, &tls.client_key) {
        (Some(cert), Some(key)) => Ok(Some((cert, key))),
        (None, None) => Ok(None),
        _ => Err(DbError::Tls(
            "a client certificate needs both the certificate and its key".into(),
        )),
    }
}

/// The name the server's certificate must match: the host typed, also
/// through a tunnel.
pub(crate) fn cert_host(cfg: &rt_core::ConnectionConfig) -> String {
    match &cfg.endpoint {
        rt_core::Endpoint::Tcp { host, .. } => host.clone(),
        _ => "localhost".to_string(),
    }
}

/// For `VerifyCa` on MySQL: a name the server's certificate is valid for,
/// when `e` failed on the name alone. `mysql_async` 0.37 skips name errors
/// by looking for "NotValidForName" in the error text, which rustls 0.23's
/// `NotValidForNameContext` no longer contains, so its VERIFY_CA refuses a
/// wrong name. webpki checks the chain and dates before the name, so this
/// error means everything else passed, and connecting again with one of the
/// certificate's own names checks the same chain without the name.
pub(crate) fn name_valid_for_retry(e: &(dyn std::error::Error + 'static)) -> Option<String> {
    let mut next = Some(e);
    while let Some(err) = next {
        let rustls = err.downcast_ref::<rustls::Error>().or_else(|| {
            err.downcast_ref::<std::io::Error>()
                .and_then(|io| io.get_ref())
                .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        });
        if let Some(rustls::Error::InvalidCertificate(CertificateError::NotValidForNameContext {
            presented,
            ..
        })) = rustls
        {
            return presented.iter().find_map(|n| presented_name(n));
        }
        next = err.source();
    }
    None
}

/// `DnsName("db.example.com")` → `db.example.com`; `IpAddress(10.0.0.1)` →
/// `10.0.0.1` (webpki's `Debug` of a subject alternative name). A wildcard
/// stands for any one label.
fn presented_name(n: &str) -> Option<String> {
    if let Some(dns) = n
        .strip_prefix("DnsName(\"")
        .and_then(|r| r.strip_suffix("\")"))
    {
        return Some(dns.replacen('*', "any", 1));
    }
    n.strip_prefix("IpAddress(")
        .and_then(|r| r.strip_suffix(')'))
        .map(str::to_string)
}

/// A readable reason for a failed TLS connection, if `e`'s chain shows one.
/// Never includes certificate contents beyond the reason.
pub(crate) fn failure(e: &(dyn std::error::Error + 'static), host: &str) -> Option<DbError> {
    let mut chain = String::new();
    let mut next = Some(e);
    while let Some(err) = next {
        chain.push_str(&format!("{err} | {err:?} | "));
        next = err.source();
    }
    let reason = if chain.contains("NotValidForName") {
        format!("the server's certificate isn't valid for {host}")
    } else if chain.contains("UnknownIssuer") || chain.contains("BadSignature") {
        "the server's certificate isn't signed by a trusted CA".to_string()
    } else if chain.contains("Expired") {
        "the server's certificate has expired".to_string()
    } else if chain.contains("NotValidYet") {
        "the server's certificate isn't valid yet".to_string()
    } else if chain.contains("CertificateRequired") || chain.contains("certificate required") {
        "the server asks for a client certificate".to_string()
    } else if chain.contains("server does not support TLS")
        || chain.contains("NoClientSslFlagFromServer")
    {
        "the server doesn't offer TLS".to_string()
    } else {
        return None;
    };
    Some(DbError::Tls(reason))
}

#[derive(Debug)]
struct Verifier {
    /// The webpki check, for every mode but `Nothing`.
    inner: Option<Arc<WebPkiServerVerifier>>,
    verify: Verify,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let Some(inner) = &self.inner else {
            return Ok(ServerCertVerified::assertion());
        };
        // webpki checks the chain (and dates) first, the name last: a name
        // error means everything else passed.
        match inner.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now) {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) if self.verify == Verify::Chain => Ok(ServerCertVerified::assertion()),
            other => other,
        }
    }

    // The handshake's signatures are always checked: they prove the server
    // holds the certificate's key.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_map_to_checks() {
        let mut t = TlsConfig::default();
        let cases = [
            (TlsMode::Disable, None, None),
            (TlsMode::Prefer, None, Some(Verify::Nothing)),
            (TlsMode::Require, None, Some(Verify::Nothing)),
            (TlsMode::Require, Some("ca.crt"), Some(Verify::Chain)),
            (TlsMode::VerifyCa, None, Some(Verify::ChainAndName)),
            (TlsMode::VerifyCa, Some("ca.crt"), Some(Verify::Chain)),
            (
                TlsMode::VerifyFull,
                Some("ca.crt"),
                Some(Verify::ChainAndName),
            ),
        ];
        for (mode, ca, expected) in cases {
            t.mode = mode;
            t.ca_file = ca.map(Into::into);
            assert_eq!(verify(&t), expected, "{mode:?} {ca:?}");
        }
    }

    #[test]
    fn presented_names() {
        assert_eq!(
            presented_name("DnsName(\"localhost\")").as_deref(),
            Some("localhost")
        );
        assert_eq!(
            presented_name("DnsName(\"*.example.com\")").as_deref(),
            Some("any.example.com")
        );
        assert_eq!(
            presented_name("IpAddress(127.0.0.1)").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(presented_name("DirectoryName"), None);
    }

    #[test]
    fn half_a_client_identity_is_refused() {
        let t = TlsConfig {
            mode: TlsMode::Require,
            client_cert: Some("c.crt".into()),
            ..Default::default()
        };
        assert!(matches!(client_config(&t), Err(DbError::Tls(_))));
    }
}
