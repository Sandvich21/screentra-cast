//! TLS for the PostgreSQL connection (0.1.18).
//!
//! Settings use the libpq names, in the connection string (`SIGNAGE_DATABASE_URL`, URL query or `key=value` form) or,
//! when the string does not set them, in `server.env`:
//!
//! | Connection string | server.env                      | Meaning |
//! |-------------------|---------------------------------|---------|
//! | `sslmode`         | `SIGNAGE_DATABASE_SSLMODE`      | `disable`, `prefer`, `require`, `verify-ca`, `verify-full` |
//! | `sslrootcert`     | `SIGNAGE_DATABASE_SSLROOTCERT`  | CA certificates (PEM file), or `system` for the bundled public roots |
//! | `sslcert`         | `SIGNAGE_DATABASE_SSLCERT`      | Optional client certificate chain (PEM) |
//! | `sslkey`          | `SIGNAGE_DATABASE_SSLKEY`       | Its private key (PEM); required with `sslcert` |
//!
//! Nothing set means `disable`: the connection behaves exactly as before 0.1.18 (the installer uses the local Unix
//! socket). As in libpq, `prefer`/`require` without `sslrootcert` encrypt without checking the certificate and with
//! `sslrootcert` they check the chain (`verify-ca`); `verify-full` also checks the host name. Unix-socket connections
//! never use TLS (PostgreSQL does not offer it there; libpq ignores `sslmode` for them). `require` and stronger never
//! fall back to plain text, and a TLS setting that cannot be loaded stops startup instead of being skipped.
//! Channel binding (`SCRAM-SHA-256-PLUS`) is not offered; SCRAM-SHA-256 is used over the TLS session.

use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect, TlsStream};
use tokio_rustls::rustls;
use tokio_rustls::rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use tokio_rustls::rustls::{CertificateError, DigitallySignedStruct, RootCertStore, SignatureScheme};

pub const ENV_SSLMODE: &str = "SIGNAGE_DATABASE_SSLMODE";
pub const ENV_SSLROOTCERT: &str = "SIGNAGE_DATABASE_SSLROOTCERT";
pub const ENV_SSLCERT: &str = "SIGNAGE_DATABASE_SSLCERT";
pub const ENV_SSLKEY: &str = "SIGNAGE_DATABASE_SSLKEY";

/// Connection-string keys this module handles (tokio-postgres does not know the verify modes or the file settings).
const TLS_KEYS: [&str; 4] = ["sslmode", "sslrootcert", "sslcert", "sslkey"];
const MAX_PEM_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SslMode {
    Disable,
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

impl SslMode {
    fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "disable" => Ok(Self::Disable),
            "prefer" => Ok(Self::Prefer),
            "require" => Ok(Self::Require),
            "verify-ca" => Ok(Self::VerifyCa),
            "verify-full" => Ok(Self::VerifyFull),
            "allow" => Err("PostgreSQL sslmode=allow is not supported; use disable, prefer, require, verify-ca or verify-full".into()),
            other => Err(format!("unknown PostgreSQL sslmode {other:?}; use disable, prefer, require, verify-ca or verify-full")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Prefer => "prefer",
            Self::Require => "require",
            Self::VerifyCa => "verify-ca",
            Self::VerifyFull => "verify-full",
        }
    }

    /// `require` and stronger: never fall back to plain text.
    pub fn requires_tls(self) -> bool {
        matches!(self, Self::Require | Self::VerifyCa | Self::VerifyFull)
    }
}

/// TLS settings resolved from the connection string and server.env.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TlsSettings {
    mode: Option<SslMode>,
    pub root_cert: Option<String>,
    pub client_cert: Option<PathBuf>,
    pub client_key: Option<PathBuf>,
}

impl TlsSettings {
    /// The configured mode; `disable` when nothing is set (the pre-0.1.18 behaviour).
    pub fn mode(&self) -> SslMode {
        self.mode.unwrap_or(SslMode::Disable)
    }

    fn set(&mut self, key: &str, value: String) -> Result<(), String> {
        match key {
            "sslmode" => self.mode = Some(SslMode::parse(&value)?),
            "sslrootcert" => self.root_cert = Some(value).filter(|value| !value.is_empty()),
            "sslcert" => self.client_cert = Some(PathBuf::from(value)).filter(|value| !value.as_os_str().is_empty()),
            "sslkey" => self.client_key = Some(PathBuf::from(value)).filter(|value| !value.as_os_str().is_empty()),
            _ => {}
        }
        Ok(())
    }

    /// Fill settings the connection string did not set from server.env (`lookup` is `std::env::var` outside tests).
    fn fill_from_environment(&mut self, lookup: impl Fn(&str) -> Option<String>) -> Result<(), String> {
        let value = |name: &str| lookup(name).map(|value| value.trim().to_string()).filter(|value| !value.is_empty());
        if self.mode.is_none() {
            if let Some(mode) = value(ENV_SSLMODE) {
                self.mode = Some(SslMode::parse(&mode)?);
            }
        }
        if self.root_cert.is_none() {
            self.root_cert = value(ENV_SSLROOTCERT);
        }
        if self.client_cert.is_none() {
            self.client_cert = value(ENV_SSLCERT).map(PathBuf::from);
        }
        if self.client_key.is_none() {
            self.client_key = value(ENV_SSLKEY).map(PathBuf::from);
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), String> {
        if self.client_cert.is_some() != self.client_key.is_some() {
            return Err("PostgreSQL client certificate needs both sslcert and sslkey".into());
        }
        if matches!(self.mode(), SslMode::VerifyCa | SslMode::VerifyFull) && self.root_cert.is_none() {
            return Err(format!(
                "PostgreSQL sslmode={} needs sslrootcert (a CA certificate PEM file, or \"system\")",
                self.mode().as_str()
            ));
        }
        Ok(())
    }

    /// libpq environment for pg_dump/psql so backups and restores use the same TLS settings.
    pub fn tool_environment(&self) -> Vec<(String, String)> {
        let mut environment = Vec::new();
        if let Some(mode) = self.mode {
            environment.push(("PGSSLMODE".to_string(), mode.as_str().to_string()));
        }
        if let Some(root) = &self.root_cert {
            environment.push(("PGSSLROOTCERT".to_string(), root.clone()));
        }
        if let Some(cert) = &self.client_cert {
            environment.push(("PGSSLCERT".to_string(), cert.to_string_lossy().into_owned()));
        }
        if let Some(key) = &self.client_key {
            environment.push(("PGSSLKEY".to_string(), key.to_string_lossy().into_owned()));
        }
        environment
    }
}

/// Split the TLS settings out of a connection string (URL or libpq `key=value` form) and fill the rest from
/// server.env. Returns the connection string without them, ready for `tokio_postgres::Config`.
pub fn split_connection_string(connection: &str) -> Result<(String, TlsSettings), String> {
    split_connection_string_with(connection, |name| std::env::var(name).ok())
}

pub(crate) fn split_connection_string_with(
    connection: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<(String, TlsSettings), String> {
    let trimmed = connection.trim();
    let mut settings = TlsSettings::default();
    let stripped = if trimmed.contains("://") {
        split_url(trimmed, &mut settings)?
    } else {
        split_key_value(trimmed, &mut settings)?
    };
    settings.fill_from_environment(lookup)?;
    settings.validate()?;
    Ok((stripped, settings))
}

fn split_url(url: &str, settings: &mut TlsSettings) -> Result<String, String> {
    let (base, rest) = match url.split_once('?') {
        Some((base, rest)) => (base, rest),
        None => return Ok(url.to_string()),
    };
    let (query, fragment) = match rest.split_once('#') {
        Some((query, fragment)) => (query, Some(fragment)),
        None => (rest, None),
    };
    let mut kept = Vec::new();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (raw_key, raw_value) = pair.split_once('=').unwrap_or((pair, ""));
        let decode = |value: &str| {
            urlencoding::decode(&value.replace('+', " "))
                .map(|decoded| decoded.into_owned())
                .map_err(|_| "Invalid percent-encoding in PostgreSQL database URL".to_string())
        };
        let key = decode(raw_key)?;
        if TLS_KEYS.contains(&key.as_str()) {
            settings.set(&key, decode(raw_value)?)?;
        } else {
            kept.push(pair);
        }
    }
    let mut out = base.to_string();
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    Ok(out)
}

/// libpq `key = value` pairs; values may be single-quoted with backslash escapes. Unrelated pairs are kept verbatim.
fn split_key_value(connection: &str, settings: &mut TlsSettings) -> Result<String, String> {
    let bytes = connection.as_bytes();
    let mut kept: Vec<&str> = Vec::new();
    let mut index = 0;
    let invalid = || "Invalid PostgreSQL connection string".to_string();
    while index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let start = index;
        while index < bytes.len() && bytes[index] != b'=' && !bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        let key = &connection[start..index];
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if key.is_empty() || index >= bytes.len() || bytes[index] != b'=' {
            return Err(invalid());
        }
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        let mut value = String::new();
        if index < bytes.len() && bytes[index] == b'\'' {
            index += 1;
            let mut closed = false;
            while index < bytes.len() {
                match bytes[index] {
                    b'\\' if index + 1 < bytes.len() => {
                        let next = connection[index + 1..].chars().next().ok_or_else(invalid)?;
                        value.push(next);
                        index += 1 + next.len_utf8();
                    }
                    b'\'' => {
                        index += 1;
                        closed = true;
                        break;
                    }
                    _ => {
                        let next = connection[index..].chars().next().ok_or_else(invalid)?;
                        value.push(next);
                        index += next.len_utf8();
                    }
                }
            }
            if !closed {
                return Err(invalid());
            }
        } else {
            let value_start = index;
            while index < bytes.len() && !bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            value.push_str(&connection[value_start..index]);
        }
        if TLS_KEYS.contains(&key) {
            settings.set(key, value)?;
        } else {
            kept.push(&connection[start..index]);
        }
    }
    Ok(kept.join(" "))
}

/// The tokio-postgres connector for these settings, applied to `config` (sets its `sslmode`).
pub fn configure(config: &mut tokio_postgres::Config, settings: &TlsSettings) -> Result<MakeDbTls, String> {
    let tcp_hosts = config
        .get_hosts()
        .iter()
        .filter(|host| matches!(host, tokio_postgres::config::Host::Tcp(_)))
        .count();
    let mut mode = settings.mode();
    if tcp_hosts == 0 && mode != SslMode::Disable {
        // Unix socket only: PostgreSQL never offers TLS there, and libpq ignores sslmode for it.
        log::info!("PostgreSQL uses a Unix socket; sslmode={} does not apply to it", mode.as_str());
        mode = SslMode::Disable;
    }
    if mode.requires_tls() && tcp_hosts != config.get_hosts().len() {
        return Err(format!(
            "PostgreSQL sslmode={} cannot be combined with Unix-socket hosts in the same connection string",
            mode.as_str()
        ));
    }
    config.ssl_mode(match mode {
        SslMode::Disable => tokio_postgres::config::SslMode::Disable,
        SslMode::Prefer => tokio_postgres::config::SslMode::Prefer,
        SslMode::Require | SslMode::VerifyCa | SslMode::VerifyFull => tokio_postgres::config::SslMode::Require,
    });
    if mode == SslMode::Disable {
        return Ok(MakeDbTls { config: None });
    }
    Ok(MakeDbTls { config: Some(Arc::new(client_config(mode, settings)?)) })
}

/// Parse a connection string with its TLS settings into a config and connector.
pub fn config_and_connector(connection: &str) -> Result<(tokio_postgres::Config, MakeDbTls, TlsSettings), String> {
    let (stripped, settings) = split_connection_string(connection)?;
    let mut config: tokio_postgres::Config = stripped
        .parse()
        .map_err(|error| format!("invalid PostgreSQL connection string: {error}"))?;
    let connector = configure(&mut config, &settings)?;
    Ok((config, connector, settings))
}

fn read_pem(path: &Path, what: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|error| format!("PostgreSQL {what} {}: {error}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(MAX_PEM_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("PostgreSQL {what} {}: {error}", path.display()))?;
    if bytes.len() as u64 > MAX_PEM_BYTES {
        return Err(format!("PostgreSQL {what} {} is larger than 1 MiB", path.display()));
    }
    Ok(bytes)
}

fn load_certificates(path: &Path, what: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let pem = read_pem(path, what)?;
    let certificates = CertificateDer::pem_slice_iter(&pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("PostgreSQL {what} {}: {error}", path.display()))?;
    if certificates.is_empty() {
        return Err(format!("PostgreSQL {what} {} holds no PEM certificate", path.display()));
    }
    Ok(certificates)
}

fn root_store(root: &str) -> Result<RootCertStore, String> {
    let mut store = RootCertStore::empty();
    if root.eq_ignore_ascii_case("system") {
        store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        return Ok(store);
    }
    for certificate in load_certificates(Path::new(root), "sslrootcert")? {
        store
            .add(certificate)
            .map_err(|error| format!("PostgreSQL sslrootcert {root}: {error}"))?;
    }
    Ok(store)
}

fn client_config(mode: SslMode, settings: &TlsSettings) -> Result<rustls::ClientConfig, String> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("PostgreSQL TLS setup: {error}"))?;
    // libpq: prefer/require check the chain when a root certificate is configured.
    let effective = match (mode, settings.root_cert.is_some()) {
        (SslMode::Prefer | SslMode::Require, true) => SslMode::VerifyCa,
        (mode, _) => mode,
    };
    let verifier: Arc<dyn ServerCertVerifier> = match effective {
        SslMode::VerifyFull | SslMode::VerifyCa => {
            let root = settings.root_cert.as_deref().unwrap_or("system");
            let webpki = rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(root_store(root)?), provider.clone())
                .build()
                .map_err(|error| format!("PostgreSQL TLS setup: {error}"))?;
            Arc::new(ChainVerifier { inner: webpki, check_name: effective == SslMode::VerifyFull })
        }
        _ => Arc::new(EncryptOnlyVerifier { provider: provider.clone() }),
    };
    let builder = builder.dangerous().with_custom_certificate_verifier(verifier);
    match (&settings.client_cert, &settings.client_key) {
        (Some(cert), Some(key)) => {
            let chain = load_certificates(cert, "sslcert")?;
            let key_pem = read_pem(key, "sslkey")?;
            let key = PrivateKeyDer::from_pem_slice(&key_pem)
                .map_err(|error| format!("PostgreSQL sslkey {}: {error}", key.display()))?;
            builder
                .with_client_auth_cert(chain, key)
                .map_err(|error| format!("PostgreSQL client certificate: {error}"))
        }
        _ => Ok(builder.with_no_client_auth()),
    }
}

/// verify-full (WebPKI chain and host name) or verify-ca (chain only).
#[derive(Debug)]
struct ChainVerifier {
    inner: Arc<rustls::client::WebPkiServerVerifier>,
    check_name: bool,
}

impl ServerCertVerifier for ChainVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self.inner.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now) {
            // The chain is checked before the name, so a name mismatch means the chain itself was valid.
            Err(rustls::Error::InvalidCertificate(CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. }))
                if !self.check_name =>
            {
                Ok(ServerCertVerified::assertion())
            }
            other => other,
        }
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// prefer/require without a root certificate (libpq semantics): encrypt, check the handshake signatures, but do not
/// check who issued the certificate.
#[derive(Debug)]
struct EncryptOnlyVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for EncryptOnlyVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// `MakeTlsConnect` for tokio-postgres and deadpool: no TLS (`disable`) or rustls with the configured verifier.
#[derive(Clone)]
pub struct MakeDbTls {
    config: Option<Arc<rustls::ClientConfig>>,
}

impl MakeDbTls {
    pub fn uses_tls(&self) -> bool {
        self.config.is_some()
    }
}

impl<S> MakeTlsConnect<S> for MakeDbTls
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = DbTlsStream<S>;
    type TlsConnect = DbTlsConnect;
    type Error = io::Error;

    fn make_tls_connect(&mut self, domain: &str) -> Result<DbTlsConnect, io::Error> {
        let Some(config) = self.config.clone() else {
            return Ok(DbTlsConnect { config: None, server_name: None });
        };
        let server_name = ServerName::try_from(domain.to_string())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid PostgreSQL TLS host name {domain:?}")))?;
        Ok(DbTlsConnect { config: Some(config), server_name: Some(server_name) })
    }
}

pub struct DbTlsConnect {
    config: Option<Arc<rustls::ClientConfig>>,
    server_name: Option<ServerName<'static>>,
}

impl<S> TlsConnect<S> for DbTlsConnect
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = DbTlsStream<S>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = Result<DbTlsStream<S>, io::Error>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        Box::pin(async move {
            let (Some(config), Some(server_name)) = (self.config, self.server_name) else {
                return Err(io::Error::other("PostgreSQL TLS is disabled"));
            };
            let stream = tokio_rustls::TlsConnector::from(config).connect(server_name, stream).await?;
            Ok(DbTlsStream { inner: Box::new(stream) })
        })
    }

}

pub struct DbTlsStream<S> {
    inner: Box<tokio_rustls::client::TlsStream<S>>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for DbTlsStream<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for DbTlsStream<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut *self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.inner).poll_shutdown(cx)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> TlsStream for DbTlsStream<S> {
    fn channel_binding(&self) -> ChannelBinding {
        ChannelBinding::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn split(connection: &str, env: &[(&str, &str)]) -> Result<(String, TlsSettings), String> {
        let env: HashMap<String, String> = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        split_connection_string_with(connection, |name| env.get(name).cloned())
    }

    #[test]
    fn nothing_configured_keeps_the_pre_tls_behaviour() {
        let (stripped, settings) = split("host=/var/run/postgresql dbname=screentra_cast user=board", &[]).unwrap();
        assert_eq!(stripped, "host=/var/run/postgresql dbname=screentra_cast user=board");
        assert_eq!(settings, TlsSettings::default());
        assert_eq!(settings.mode(), SslMode::Disable);
        assert!(settings.tool_environment().is_empty());
        let mut config: tokio_postgres::Config = stripped.parse().unwrap();
        let connector = configure(&mut config, &settings).unwrap();
        assert!(!connector.uses_tls());
        assert_eq!(config.get_ssl_mode(), tokio_postgres::config::SslMode::Disable);
    }

    #[test]
    fn url_settings_are_taken_out_and_the_rest_is_kept() {
        let (stripped, settings) = split(
            "postgres://u:p%40ss@db.example:6432/screentra?application_name=cast&sslmode=verify-full&sslrootcert=%2Fetc%2Fca%20dir%2Froot.pem&connect_timeout=5",
            &[],
        )
        .unwrap();
        assert_eq!(stripped, "postgres://u:p%40ss@db.example:6432/screentra?application_name=cast&connect_timeout=5");
        assert_eq!(settings.mode(), SslMode::VerifyFull);
        assert_eq!(settings.root_cert.as_deref(), Some("/etc/ca dir/root.pem"));
        let (stripped, _) = split("postgresql://db/screentra?sslmode=require", &[]).unwrap();
        assert_eq!(stripped, "postgresql://db/screentra");
    }

    #[test]
    fn key_value_settings_are_taken_out_including_quoted_values() {
        let (stripped, settings) = split(
            "host=db.example  sslmode = verify-ca dbname=screentra sslrootcert='/etc/my ca/it\\'s.pem' sslcert=/c.pem sslkey=/k.pem password='a b'",
            &[],
        )
        .unwrap();
        assert_eq!(stripped, "host=db.example dbname=screentra password='a b'");
        assert_eq!(settings.mode(), SslMode::VerifyCa);
        assert_eq!(settings.root_cert.as_deref(), Some("/etc/my ca/it's.pem"));
        assert_eq!(settings.client_cert.as_deref(), Some(Path::new("/c.pem")));
        assert_eq!(settings.client_key.as_deref(), Some(Path::new("/k.pem")));
        assert!(split("host=db sslrootcert='unterminated", &[]).is_err());
        assert!(split("host=db junk", &[]).is_err());
    }

    #[test]
    fn server_env_fills_what_the_connection_string_does_not_set() {
        let env = [
            (ENV_SSLMODE, "verify-full"),
            (ENV_SSLROOTCERT, "/etc/screentra-cast/pg-ca.pem"),
            (ENV_SSLCERT, "/etc/screentra-cast/pg-client.pem"),
            (ENV_SSLKEY, "/etc/screentra-cast/pg-client.key"),
        ];
        let (_, settings) = split("host=db dbname=screentra", &env).unwrap();
        assert_eq!(settings.mode(), SslMode::VerifyFull);
        assert_eq!(settings.root_cert.as_deref(), Some("/etc/screentra-cast/pg-ca.pem"));
        assert_eq!(settings.client_key.as_deref(), Some(Path::new("/etc/screentra-cast/pg-client.key")));
        // The connection string wins.
        let (_, settings) = split("host=db dbname=screentra sslmode=require sslrootcert=/own.pem", &env).unwrap();
        assert_eq!(settings.mode(), SslMode::Require);
        assert_eq!(settings.root_cert.as_deref(), Some("/own.pem"));
        assert_eq!(
            settings.tool_environment(),
            vec![
                ("PGSSLMODE".to_string(), "require".to_string()),
                ("PGSSLROOTCERT".to_string(), "/own.pem".to_string()),
                ("PGSSLCERT".to_string(), "/etc/screentra-cast/pg-client.pem".to_string()),
                ("PGSSLKEY".to_string(), "/etc/screentra-cast/pg-client.key".to_string()),
            ]
        );
    }

    #[test]
    fn invalid_settings_are_refused() {
        for (connection, needle) in [
            ("host=db sslmode=verify-full", "needs sslrootcert"),
            ("host=db sslmode=verify-ca", "needs sslrootcert"),
            ("host=db sslmode=require sslcert=/c.pem", "both sslcert and sslkey"),
            ("host=db sslmode=require sslkey=/k.pem", "both sslcert and sslkey"),
            ("host=db sslmode=allow", "not supported"),
            ("postgres://db/x?sslmode=bogus", "unknown PostgreSQL sslmode"),
        ] {
            let error = split(connection, &[]).unwrap_err();
            assert!(error.contains(needle), "{connection}: {error}");
        }
        assert!(split("host=db", &[(ENV_SSLMODE, "nope")]).unwrap_err().contains("unknown"));
    }

    #[test]
    fn unix_sockets_never_use_tls_and_cannot_be_mixed_with_required_tls() {
        let (stripped, settings) = split("host=/var/run/postgresql dbname=x sslmode=require", &[]).unwrap();
        let mut config: tokio_postgres::Config = stripped.parse().unwrap();
        assert!(!configure(&mut config, &settings).unwrap().uses_tls());
        assert_eq!(config.get_ssl_mode(), tokio_postgres::config::SslMode::Disable);

        let (stripped, settings) = split("host=/var/run/postgresql,db.example dbname=x sslmode=require", &[]).unwrap();
        let mut config: tokio_postgres::Config = stripped.parse().unwrap();
        assert!(configure(&mut config, &settings).is_err());
    }

    #[test]
    fn missing_or_bad_certificate_files_stop_startup() {
        let dir = std::env::temp_dir().join(format!("db-tls-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.pem");
        std::fs::write(&bad, "not a certificate").unwrap();
        for root in [dir.join("missing.pem"), bad] {
            let (stripped, settings) = split(&format!("host=db.example dbname=x sslmode=verify-full sslrootcert={}", root.display()), &[]).unwrap();
            let mut config: tokio_postgres::Config = stripped.parse().unwrap();
            assert!(configure(&mut config, &settings).is_err(), "{}", root.display());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remote_hosts_warn_unless_the_certificate_is_checked() {
        let warn = |connection: &str| {
            let (_, settings) = split(connection, &[]).unwrap();
            crate::postgres::remote_connection_warning_for_tests(&["db.example".to_string()], &settings)
        };
        assert!(warn("host=db.example").unwrap().contains("not encrypted"));
        assert!(warn("host=db.example sslmode=prefer").unwrap().contains("plain text"));
        assert!(warn("host=db.example sslmode=require").unwrap().contains("does not check"));
        assert!(warn("host=db.example sslmode=verify-full sslrootcert=system").is_none());
        assert!(warn("host=db.example sslmode=require sslrootcert=/ca.pem").is_none());
    }

    /// Live tests against the TLS cluster from `TEST_PG_TLS=1 tools/test-postgres.sh`. Skipped when it is not
    /// running, unless TEST_PG_TLS_REQUIRED=1 (CI), where a missing cluster fails the test.
    fn live() -> Option<HashMap<&'static str, String>> {
        let keys = ["TEST_PG_TLS_PORT", "TEST_PG_TLS_CA", "TEST_PG_TLS_WRONG_CA", "TEST_PG_TLS_CLIENT_CERT", "TEST_PG_TLS_CLIENT_KEY"];
        let values: Option<HashMap<_, _>> = keys.iter().map(|key| std::env::var(key).ok().map(|value| (*key, value))).collect();
        if values.is_none() {
            assert_ne!(std::env::var("TEST_PG_TLS_REQUIRED").as_deref(), Ok("1"), "TEST_PG_TLS_* not set: run with TEST_PG_TLS=1 tools/test-postgres.sh");
            eprintln!("skipping live PostgreSQL TLS test: run with TEST_PG_TLS=1 tools/test-postgres.sh");
        }
        values
    }

    async fn session_ssl(connection: &str) -> Result<bool, String> {
        let (config, connector, _) = config_and_connector(connection)?;
        let (client, conn) = config.connect(connector).await.map_err(|error| format!("{error:?}"))?;
        tokio::spawn(conn);
        let row = client
            .query_one("SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()", &[])
            .await
            .map_err(|error| error.to_string())?;
        row.try_get::<_, bool>(0).map_err(|error| error.to_string())
    }

    #[tokio::test]
    async fn live_tls_modes_against_a_tls_postgres() {
        let Some(env) = live() else { return };
        let port = &env["TEST_PG_TLS_PORT"];
        let ca = &env["TEST_PG_TLS_CA"];
        let base = |host: &str, user: &str| format!("host={host} port={port} dbname=postgres user={user}");

        // verify-full: chain and host name ("localhost" is the certificate name).
        assert!(session_ssl(&format!("{} sslmode=verify-full sslrootcert={ca}", base("localhost", "tls_only"))).await.unwrap());
        // URL form too.
        assert!(session_ssl(&format!("postgres://tls_only@localhost:{port}/postgres?sslmode=verify-full&sslrootcert={}", urlencoding::encode(ca))).await.unwrap());
        // verify-full to an address the certificate does not name fails; verify-ca accepts it.
        assert!(session_ssl(&format!("{} sslmode=verify-full sslrootcert={ca}", base("127.0.0.1", "tls_only"))).await.is_err());
        assert!(session_ssl(&format!("{} sslmode=verify-ca sslrootcert={ca}", base("127.0.0.1", "tls_only"))).await.unwrap());
        // A certificate from another CA is refused (verify-ca, verify-full, and require with a root certificate).
        let wrong = &env["TEST_PG_TLS_WRONG_CA"];
        for mode in ["verify-full", "verify-ca", "require"] {
            let result = session_ssl(&format!("{} sslmode={mode} sslrootcert={wrong}", base("localhost", "tls_only"))).await;
            assert!(result.is_err(), "{mode} with the wrong CA must fail");
        }
        // require/prefer without a root certificate encrypt.
        assert!(session_ssl(&format!("{} sslmode=require", base("127.0.0.1", "tls_only"))).await.unwrap());
        assert!(session_ssl(&format!("{} sslmode=prefer", base("127.0.0.1", "tls_only"))).await.unwrap());
        // disable (and the default) do not: a TLS-only role is refused.
        assert!(session_ssl(&base("127.0.0.1", "tls_only")).await.is_err());
        assert!(session_ssl(&format!("{} sslmode=disable", base("127.0.0.1", "tls_only"))).await.is_err());
        assert!(!session_ssl(&base("127.0.0.1", "postgres")).await.unwrap());
    }

    #[tokio::test]
    async fn live_client_certificate_authentication() {
        let Some(env) = live() else { return };
        let port = &env["TEST_PG_TLS_PORT"];
        let ca = &env["TEST_PG_TLS_CA"];
        let base = format!("host=localhost port={port} dbname=postgres user=tls_cert sslmode=verify-full sslrootcert={ca}");
        assert!(session_ssl(&base).await.is_err(), "cert role without a client certificate");
        let with_cert = format!("{base} sslcert={} sslkey={}", env["TEST_PG_TLS_CLIENT_CERT"], env["TEST_PG_TLS_CLIENT_KEY"]);
        assert!(session_ssl(&with_cert).await.unwrap());
    }

    #[tokio::test]
    async fn live_pool_and_backup_tools_use_tls() {
        let Some(env) = live() else { return };
        let port = &env["TEST_PG_TLS_PORT"];
        let ca = &env["TEST_PG_TLS_CA"];
        let url = format!("host=localhost port={port} dbname=postgres user=tls_only sslmode=verify-full sslrootcert={ca}");
        let pool = crate::postgres::build_pool(&url).unwrap();
        let client = pool.get().await.unwrap();
        let row = client.query_one("SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()", &[]).await.unwrap();
        assert!(row.try_get::<_, bool>(0).unwrap());

        // pg_dump/psql get the same settings (PGSSLMODE/PGSSLROOTCERT), so a TLS-only role works for backups.
        let environment = crate::backup_api::postgres_tool_environment_from_url(&url).unwrap();
        assert!(environment.contains(&("PGSSLMODE".to_string(), "verify-full".to_string())));
        assert!(environment.contains(&("PGSSLROOTCERT".to_string(), ca.clone())));
        let output = std::process::Command::new("psql")
            .args(["-XAtc", "SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()"])
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .envs(environment)
            .output()
            .expect("run psql");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "t");
    }
}
