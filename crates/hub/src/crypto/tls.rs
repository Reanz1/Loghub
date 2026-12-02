//! Self-signed hub certificate, created on first run and pinned by collectors.

use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::sync::Arc;

use axum_server::tls_rustls::RustlsConfig;
use loghub_tls::{Fingerprint, PeerPin, Strength};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use time::{Duration, OffsetDateTime};

use super::{CryptoError, Result, write_atomic};

/// A hub certificate with its private key (PKCS#8 DER) and pin fingerprint.
pub struct CertBundle {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub fingerprint: Fingerprint,
}

impl std::fmt::Debug for CertBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertBundle")
            .field("fingerprint", &self.fingerprint.to_string())
            .finish_non_exhaustive()
    }
}

/// The serving TLS config plus what is needed to rebuild it when the owner
/// changes the collector encryption strength.
pub struct ServerTls {
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    config: RustlsConfig,
}

impl std::fmt::Debug for ServerTls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ServerTls(<redacted>)")
    }
}

impl ServerTls {
    pub fn new(cert: &CertBundle, strength: Strength) -> std::result::Result<Self, rustls::Error> {
        let config =
            loghub_tls::server_config(cert.cert_der.clone(), cert.key_der.clone(), strength)?;
        Ok(ServerTls {
            cert_der: cert.cert_der.clone(),
            key_der: cert.key_der.clone(),
            config: RustlsConfig::from_config(config),
        })
    }

    /// The live config handed to the server; [`reload`](Self::reload) swaps
    /// its contents for new handshakes.
    pub fn rustls_config(&self) -> RustlsConfig {
        self.config.clone()
    }

    /// A server config for `strength` with this certificate. Nothing changes
    /// until it is passed to [`reload`](Self::reload).
    pub fn build(
        &self,
        strength: Strength,
    ) -> std::result::Result<Arc<rustls::ServerConfig>, rustls::Error> {
        loghub_tls::server_config(self.cert_der.clone(), self.key_der.clone(), strength)
    }

    /// Serves new handshakes with `config`. Existing connections keep their
    /// negotiated suite.
    pub fn reload(&self, config: Arc<rustls::ServerConfig>) {
        self.config.reload_from_config(config);
    }

    /// A client config for dialing a listen-mode collector with this
    /// certificate as the client certificate, offering the suites of
    /// `strength` and accepting the collector certificate `peer` allows.
    pub fn dial_config(
        &self,
        strength: Strength,
        peer: PeerPin,
    ) -> std::result::Result<Arc<rustls::ClientConfig>, rustls::Error> {
        loghub_tls::dialer_client_config(
            self.cert_der.clone(),
            self.key_der.clone(),
            strength,
            peer,
        )
    }

    /// Serves with `cert` but keeps a corrupt key, so [`build`](Self::build)
    /// fails.
    #[cfg(test)]
    pub(crate) fn with_broken_key_for_tests(cert: &CertBundle) -> ServerTls {
        let mut s = ServerTls::new(cert, Strength::Auto).expect("valid cert");
        s.key_der = b"not a key".to_vec();
        s
    }
}

fn cert_err(e: impl std::fmt::Display) -> CryptoError {
    CryptoError::Cert(e.to_string())
}

fn hostname() -> Option<String> {
    let h = std::fs::read_to_string("/etc/hostname").ok()?;
    let h = h.trim();
    let ok = !h.is_empty()
        && h.len() <= 253
        && h.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'.');
    ok.then(|| h.to_string())
}

fn generate() -> Result<(String, String, CertBundle)> {
    let mut sans = vec!["localhost".to_string()];
    if let Some(h) = hostname()
        && h != "localhost"
    {
        sans.push(h);
    }
    let mut params = rcgen::CertificateParams::new(sans).map_err(cert_err)?;
    let now = OffsetDateTime::now_utc();
    params.not_before = now - Duration::days(1);
    params.not_after = now + Duration::days(3650);
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "loghub-hub");
    let key = rcgen::KeyPair::generate().map_err(cert_err)?;
    let cert = params.self_signed(&key).map_err(cert_err)?;
    let cert_der = cert.der().to_vec();
    let bundle = CertBundle {
        fingerprint: Fingerprint::of_der(&cert_der),
        cert_der,
        key_der: key.serialize_der(),
    };
    Ok((cert.pem(), key.serialize_pem(), bundle))
}

fn tls_dir(data_dir: &Path) -> Result<std::path::PathBuf> {
    let dir = data_dir.join("tls");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    Ok(dir)
}

/// Load `tls/cert.pem` + `tls/key.pem`, creating them on first run. Existing
/// but unreadable or malformed files are an error: regenerating would
/// silently invalidate every collector's pin.
pub fn load_or_create(data_dir: &Path) -> Result<CertBundle> {
    let dir = tls_dir(data_dir)?;
    let (cert_path, key_path) = (dir.join("cert.pem"), dir.join("key.pem"));
    match (cert_path.exists(), key_path.exists()) {
        (false, false) => regenerate(data_dir),
        (true, true) => {
            let cert_der = CertificateDer::from_pem_slice(&std::fs::read(&cert_path)?)
                .map_err(|e| cert_err(format!("cert.pem: {e}")))?
                .to_vec();
            let key = PrivateKeyDer::from_pem_slice(&std::fs::read(&key_path)?)
                .map_err(|e| cert_err(format!("key.pem: {e}")))?;
            Ok(CertBundle {
                fingerprint: Fingerprint::of_der(&cert_der),
                cert_der,
                key_der: key.secret_der().to_vec(),
            })
        }
        _ => Err(cert_err("only one of tls/cert.pem and tls/key.pem exists")),
    }
}

/// Create a fresh certificate and key, atomically replacing any existing files.
pub fn regenerate(data_dir: &Path) -> Result<CertBundle> {
    let dir = tls_dir(data_dir)?;
    let (cert_pem, key_pem, bundle) = generate()?;
    write_atomic(&dir.join("key.pem"), key_pem.as_bytes(), 0o600)?;
    write_atomic(&dir.join("cert.pem"), cert_pem.as_bytes(), 0o600)?;
    Ok(bundle)
}

#[cfg(test)]
mod tests {
    use super::super::test_dir;
    use super::*;
    use loghub_tls::Strength;
    use std::os::unix::fs::PermissionsExt;

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn cert_persists_across_loads() {
        let d = test_dir("tls-persist");
        let a = load_or_create(&d).unwrap();
        let b = load_or_create(&d).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_eq!(a.cert_der, b.cert_der);
        assert_eq!(a.key_der, b.key_der);
        assert_eq!(a.fingerprint, Fingerprint::of_der(&a.cert_der));
    }

    #[test]
    fn regenerate_changes_fingerprint() {
        let d = test_dir("tls-regen");
        let a = load_or_create(&d).unwrap();
        let b = regenerate(&d).unwrap();
        assert_ne!(a.fingerprint, b.fingerprint);
        assert_eq!(load_or_create(&d).unwrap().fingerprint, b.fingerprint);
    }

    #[test]
    fn key_file_mode_0600() {
        let d = test_dir("tls-mode");
        load_or_create(&d).unwrap();
        assert_eq!(mode(&d.join("tls/key.pem")), 0o600);
        assert_eq!(mode(&d.join("tls/cert.pem")), 0o600);
        assert_eq!(mode(&d.join("tls")), 0o700);
        regenerate(&d).unwrap();
        assert_eq!(mode(&d.join("tls/key.pem")), 0o600);
    }

    #[test]
    fn corrupt_files_are_an_error_not_regenerated() {
        let d = test_dir("tls-corrupt");
        load_or_create(&d).unwrap();
        std::fs::write(d.join("tls/cert.pem"), "garbage").unwrap();
        assert!(load_or_create(&d).is_err());
        assert_eq!(
            std::fs::read_to_string(d.join("tls/cert.pem")).unwrap(),
            "garbage"
        );
    }

    #[test]
    fn output_accepted_by_server_config() {
        let d = test_dir("tls-cfg");
        let b = load_or_create(&d).unwrap();
        loghub_tls::server_config(b.cert_der, b.key_der, Strength::Auto).unwrap();
    }
}
