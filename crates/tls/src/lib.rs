//! TLS helpers shared by the Loghub hub and collector.
//!
//! The link is TLS 1.3 only, in both directions. Neither side uses a CA or
//! checks hostnames: each trusts exactly one leaf certificate, identified by its
//! SHA-256 fingerprint.
//!
//! - Collector dials hub: the collector pins the hub ([`pinned_client_config`],
//!   [`PinnedVerifier`]); the hub serves [`server_config`].
//! - Hub dials collector (listen mode): the pins are mutual. The collector
//!   serves [`listener_server_config`] and requires the hub's certificate as a
//!   client certificate ([`PinnedClientVerifier`]); the hub dials with
//!   [`dialer_client_config`] and presents that certificate.
//!
//! The hub owner picks the cipher strength with [`Strength`].
//!
//! Every config built here uses the *ring* provider explicitly; nothing relies
//! on a process-default provider.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::ring::cipher_suite::{
    TLS13_AES_128_GCM_SHA256, TLS13_AES_256_GCM_SHA384, TLS13_CHACHA20_POLY1305_SHA256,
};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, Error, OtherError, SignatureScheme,
    SupportedCipherSuite,
};
use sha2::{Digest, Sha256};

const ALPN_HTTP11: &[u8] = b"http/1.1";

/// SHA-256 fingerprint of a DER-encoded certificate.
///
/// Parses from `sha256:<64 hex>` or Proxmox's `AA:BB:…` (32 colon-separated
/// pairs), any case. Displays and serializes as `sha256:<lowercase hex>`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    /// Fingerprint of a DER-encoded certificate.
    pub fn of_der(der: &[u8]) -> Fingerprint {
        Fingerprint(Sha256::digest(der).into())
    }
}

/// Error returned when a fingerprint string cannot be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseFingerprintError;

impl fmt::Display for ParseFingerprintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid fingerprint: expected sha256:<64 hex> or 32 colon-separated hex pairs")
    }
}

impl std::error::Error for ParseFingerprintError {}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn hex_pair(pair: &[u8]) -> Option<u8> {
    match pair {
        [hi, lo] => Some(hex_val(*hi)? << 4 | hex_val(*lo)?),
        _ => None,
    }
}

impl FromStr for Fingerprint {
    type Err = ParseFingerprintError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut out = [0u8; 32];
        if let Some(hex) = s.strip_prefix("sha256:") {
            let hex = hex.as_bytes();
            if hex.len() != 64 {
                return Err(ParseFingerprintError);
            }
            for (byte, pair) in out.iter_mut().zip(hex.as_chunks::<2>().0) {
                *byte = hex_pair(pair).ok_or(ParseFingerprintError)?;
            }
        } else {
            let mut parts = s.split(':');
            for byte in out.iter_mut() {
                let part = parts.next().ok_or(ParseFingerprintError)?;
                *byte = hex_pair(part.as_bytes()).ok_or(ParseFingerprintError)?;
            }
            if parts.next().is_some() {
                return Err(ParseFingerprintError);
            }
        }
        Ok(Fingerprint(out))
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("sha256:")?;
        for b in &self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl serde::Serialize for Fingerprint {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Fingerprint {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// The leaf presented by the peer does not match the pin.
#[derive(Clone)]
struct FingerprintMismatch {
    expected: Fingerprint,
    got: Fingerprint,
}

/// Text of the pin verifier's error; callers match it in wrapped error chains.
pub const MISMATCH_TEXT: &str = "certificate fingerprint mismatch";

impl fmt::Display for FingerprintMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{MISMATCH_TEXT}: expected {}, got {}",
            self.expected, self.got
        )
    }
}

// `CertificateError::Other` renders through `Debug`, so keep it readable.
impl fmt::Debug for FingerprintMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for FingerprintMismatch {}

/// The fingerprint of the certificate a peer presented when the pin check
/// refused it, from the I/O error of a TLS handshake; `None` for any other
/// error.
pub fn presented_fingerprint(err: &std::io::Error) -> Option<Fingerprint> {
    let mut cur = err
        .get_ref()
        .map(|e| e as &(dyn std::error::Error + 'static));
    while let Some(e) = cur {
        if let Some(m) = e.downcast_ref::<FingerprintMismatch>() {
            return Some(m.got);
        }
        if let Some(Error::InvalidCertificate(CertificateError::Other(OtherError(o)))) =
            e.downcast_ref::<Error>()
            && let Some(m) = o.downcast_ref::<FingerprintMismatch>()
        {
            return Some(m.got);
        }
        cur = e.source();
    }
    None
}

fn check_pin(pin: Fingerprint, leaf: &CertificateDer<'_>) -> Result<(), Error> {
    let got = Fingerprint::of_der(leaf);
    if got != pin {
        let err = FingerprintMismatch { expected: pin, got };
        return Err(Error::InvalidCertificate(CertificateError::Other(
            OtherError(Arc::new(err)),
        )));
    }
    Ok(())
}

/// Server certificate verifier that trusts only the pinned leaf.
///
/// It accepts an end-entity certificate if and only if its SHA-256 fingerprint
/// equals the pin. Names, validity dates, CAs and intermediates are ignored.
/// Handshake signatures (TLS 1.2 and 1.3) are still verified against the
/// pinned leaf's public key with the *ring* algorithms, so a copy of the
/// certificate without its private key cannot impersonate the peer.
#[derive(Debug)]
pub struct PinnedVerifier {
    pin: Fingerprint,
    algs: WebPkiSupportedAlgorithms,
}

impl PinnedVerifier {
    /// Verifier trusting only the certificate with fingerprint `pin`.
    pub fn new(pin: Fingerprint) -> Arc<Self> {
        Arc::new(PinnedVerifier {
            pin,
            algs: rustls::crypto::ring::default_provider().signature_verification_algorithms,
        })
    }
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        check_pin(self.pin, end_entity)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// Cipher strength chosen by the hub owner for collector connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strength {
    /// AES-256-GCM, ChaCha20-Poly1305 and AES-128-GCM; the client's order wins.
    #[default]
    Auto,
    /// TLS13_AES_256_GCM_SHA384 only.
    Aes256,
    /// TLS13_CHACHA20_POLY1305_SHA256 only.
    #[serde(rename = "chacha20", alias = "cha_cha20")]
    ChaCha20,
    /// TLS13_AES_128_GCM_SHA256 only.
    Aes128,
}

/// TLS 1.3 suites the hub offers for strength `s`.
pub fn server_suites(s: Strength) -> Vec<SupportedCipherSuite> {
    match s {
        Strength::Auto => vec![
            TLS13_AES_256_GCM_SHA384,
            TLS13_CHACHA20_POLY1305_SHA256,
            TLS13_AES_128_GCM_SHA256,
        ],
        Strength::Aes256 => vec![TLS13_AES_256_GCM_SHA384],
        Strength::ChaCha20 => vec![TLS13_CHACHA20_POLY1305_SHA256],
        Strength::Aes128 => vec![TLS13_AES_128_GCM_SHA256],
    }
}

/// TLS 1.3 suites the collector offers, fastest-for-this-CPU first.
pub fn client_suites() -> Vec<SupportedCipherSuite> {
    if has_aes_hw() {
        vec![
            TLS13_AES_256_GCM_SHA384,
            TLS13_CHACHA20_POLY1305_SHA256,
            TLS13_AES_128_GCM_SHA256,
        ]
    } else {
        vec![
            TLS13_CHACHA20_POLY1305_SHA256,
            TLS13_AES_256_GCM_SHA384,
            TLS13_AES_128_GCM_SHA256,
        ]
    }
}

/// Whether this CPU has AES hardware acceleration usable by AES-GCM.
pub fn has_aes_hw() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("aes")
            && std::arch::is_x86_feature_detected!("pclmulqdq")
    }
    #[cfg(target_arch = "aarch64")]
    {
        std::arch::is_aarch64_feature_detected!("aes")
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        false
    }
}

fn ring_provider(suites: Vec<SupportedCipherSuite>) -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        cipher_suites: suites,
        ..rustls::crypto::ring::default_provider()
    })
}

/// Collector client config: TLS 1.3 only, [`client_suites`] order, ALPN
/// `http/1.1`, trusting only the certificate with fingerprint `pin`.
pub fn pinned_client_config(pin: Fingerprint) -> Arc<rustls::ClientConfig> {
    let mut config = rustls::ClientConfig::builder_with_provider(ring_provider(client_suites()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("ring provides TLS 1.3 suites and key exchange groups")
        .dangerous()
        .with_custom_certificate_verifier(PinnedVerifier::new(pin))
        .with_no_client_auth();
    config.alpn_protocols = vec![ALPN_HTTP11.to_vec()];
    Arc::new(config)
}

/// Hub server config: TLS 1.3 only, [`server_suites`] for `s`, ALPN
/// `http/1.1`. With [`Strength::Auto`] the client's suite order wins.
pub fn server_config(
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    s: Strength,
) -> Result<Arc<rustls::ServerConfig>, Error> {
    let key = PrivateKeyDer::try_from(key_der)
        .map_err(|e| Error::General(format!("invalid private key: {e}")))?;
    let mut config = rustls::ServerConfig::builder_with_provider(ring_provider(server_suites(s)))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert_der)], key)?;
    // Auto: honour the collector's preference (it knows its own CPU). Forced
    // strengths offer a single suite, so the order does not matter there.
    config.ignore_client_order = false;
    config.alpn_protocols = vec![ALPN_HTTP11.to_vec()];
    Ok(Arc::new(config))
}

/// Client-certificate verifier trusting only the pinned leaf (the hub).
///
/// Like [`PinnedVerifier`], but for the collector's listen-mode server: it
/// accepts a client certificate if and only if its fingerprint equals the pin,
/// and still verifies handshake signatures against that certificate's key.
/// Client authentication is mandatory.
#[derive(Debug)]
pub struct PinnedClientVerifier {
    pin: Fingerprint,
    algs: WebPkiSupportedAlgorithms,
}

impl PinnedClientVerifier {
    /// Verifier trusting only the client certificate with fingerprint `pin`.
    pub fn new(pin: Fingerprint) -> Arc<Self> {
        Arc::new(PinnedClientVerifier {
            pin,
            algs: rustls::crypto::ring::default_provider().signature_verification_algorithms,
        })
    }
}

impl ClientCertVerifier for PinnedClientVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        check_pin(self.pin, end_entity)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// Collector listen-mode server config: TLS 1.3 only, [`client_suites`] order
/// (this CPU's preference wins over the hub's), ALPN `http/1.1`, and a
/// mandatory client certificate that must match `hub_pin`.
pub fn listener_server_config(
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    hub_pin: Fingerprint,
) -> Result<Arc<rustls::ServerConfig>, Error> {
    let key = PrivateKeyDer::try_from(key_der)
        .map_err(|e| Error::General(format!("invalid private key: {e}")))?;
    let mut config = rustls::ServerConfig::builder_with_provider(ring_provider(client_suites()))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(PinnedClientVerifier::new(hub_pin))
        .with_single_cert(vec![CertificateDer::from(cert_der)], key)?;
    config.ignore_client_order = true;
    config.alpn_protocols = vec![ALPN_HTTP11.to_vec()];
    Ok(Arc::new(config))
}

/// What the dialing hub requires of the collector's certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerPin {
    /// Only the certificate with this fingerprint.
    Pinned(Fingerprint),
    /// Any certificate (trust on first use); the caller records what it saw.
    FirstUse,
}

/// Accepts any leaf but verifies handshake signatures, so the peer must hold
/// the private key of the certificate it presents.
#[derive(Debug)]
struct FirstUseVerifier {
    algs: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for FirstUseVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// Hub dial config: TLS 1.3 only, [`server_suites`] for `s`, ALPN `http/1.1`,
/// presenting `cert_der` as the client certificate.
pub fn dialer_client_config(
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    s: Strength,
    peer: PeerPin,
) -> Result<Arc<rustls::ClientConfig>, Error> {
    let key = PrivateKeyDer::try_from(key_der)
        .map_err(|e| Error::General(format!("invalid private key: {e}")))?;
    let verifier: Arc<dyn ServerCertVerifier> = match peer {
        PeerPin::Pinned(fp) => PinnedVerifier::new(fp),
        PeerPin::FirstUse => Arc::new(FirstUseVerifier {
            algs: rustls::crypto::ring::default_provider().signature_verification_algorithms,
        }),
    };
    let mut config = rustls::ClientConfig::builder_with_provider(ring_provider(server_suites(s)))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![CertificateDer::from(cert_der)], key)?;
    config.alpn_protocols = vec![ALPN_HTTP11.to_vec()];
    Ok(Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::crypto::ring::cipher_suite::{
        TLS13_AES_128_GCM_SHA256, TLS13_AES_256_GCM_SHA384, TLS13_CHACHA20_POLY1305_SHA256,
    };
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    struct TestCert {
        cert_der: Vec<u8>,
        key_der: Vec<u8>,
    }

    fn test_cert() -> TestCert {
        let ck = rcgen::generate_simple_self_signed(vec!["loghub-hub".to_string()]).unwrap();
        TestCert {
            cert_der: ck.cert.der().to_vec(),
            key_der: ck.signing_key.serialize_der(),
        }
    }

    /// Runs one in-memory handshake. Returns the negotiated suite and ALPN on
    /// success, or the client-side error string on failure.
    async fn handshake(
        client: Arc<rustls::ClientConfig>,
        server: Arc<rustls::ServerConfig>,
    ) -> Result<(SupportedCipherSuite, Option<Vec<u8>>), String> {
        let (c_io, s_io) = tokio::io::duplex(64 * 1024);
        // A name that is NOT in the certificate: pinning must ignore names.
        let name = ServerName::try_from("not-the-hub.invalid").unwrap();
        let connect = TlsConnector::from(client).connect(name, c_io);
        let accept = TlsAcceptor::from(server).accept(s_io);
        let (c, _s) = tokio::join!(connect, accept);
        let c = c.map_err(|e| e.to_string())?;
        let conn = c.get_ref().1;
        Ok((
            conn.negotiated_cipher_suite().unwrap(),
            conn.alpn_protocol().map(|p| p.to_vec()),
        ))
    }

    #[test]
    fn fingerprint_parses_both_formats() {
        let bytes: Vec<u8> = (0u8..32)
            .map(|i| i.wrapping_mul(37).wrapping_add(0xab))
            .collect();
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let proxmox_upper: String = bytes
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        let proxmox_lower = proxmox_upper.to_lowercase();

        let a: Fingerprint = format!("sha256:{hex}").parse().unwrap();
        let b: Fingerprint = proxmox_upper.parse().unwrap();
        let c: Fingerprint = proxmox_lower.parse().unwrap();
        let d: Fingerprint = format!("sha256:{}", hex.to_uppercase()).parse().unwrap();
        assert_eq!(a, b);
        assert_eq!(a, c);
        assert_eq!(a, d);
        assert_eq!(a.0.to_vec(), bytes);
        assert_eq!(a.to_string(), format!("sha256:{hex}"));
    }

    #[test]
    fn fingerprint_rejects_malformed() {
        let hex64 = "ab".repeat(32);
        for bad in [
            String::new(),
            "sha256:".to_string(),
            hex64.clone(),                         // missing prefix
            format!("sha256:{}", "ab".repeat(31)), // too short
            format!("sha256:{}", "ab".repeat(33)), // too long
            format!("sha256:{}zz", "ab".repeat(31)),
            format!("md5:{hex64}"),
            vec!["AB"; 31].join(":"),
            vec!["AB"; 33].join(":"),
            format!("{}:A", vec!["AB"; 31].join(":")),
            format!("{}:ABC", vec!["AB"; 31].join(":")),
            format!("{}:", vec!["AB"; 32].join(":")),
            vec!["AB"; 32].join("-"),
            format!("sha256:{}", "é".repeat(32)),
        ] {
            assert!(bad.parse::<Fingerprint>().is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn fingerprint_of_der_is_sha256() {
        // SHA-256("abc")
        let fp = Fingerprint::of_der(b"abc");
        assert_eq!(
            fp.to_string(),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn fingerprint_serde_is_display_string() {
        let fp = Fingerprint::of_der(b"abc");
        let json = serde_json::to_string(&fp).unwrap();
        assert_eq!(json, format!("\"{fp}\""));
        let back: Fingerprint = serde_json::from_str(&json).unwrap();
        assert_eq!(back, fp);
        assert!(serde_json::from_str::<Fingerprint>("\"sha256:nope\"").is_err());
    }

    #[test]
    fn strength_serde_and_default() {
        assert_eq!(Strength::default(), Strength::Auto);
        for (s, text) in [
            (Strength::Auto, "\"auto\""),
            (Strength::Aes256, "\"aes256\""),
            (Strength::ChaCha20, "\"chacha20\""),
            (Strength::Aes128, "\"aes128\""),
        ] {
            assert_eq!(serde_json::to_string(&s).unwrap(), text);
            assert_eq!(serde_json::from_str::<Strength>(text).unwrap(), s);
        }
        // serde's mechanical snake_case spelling is accepted too.
        assert_eq!(
            serde_json::from_str::<Strength>("\"cha_cha20\"").unwrap(),
            Strength::ChaCha20
        );
        assert!(serde_json::from_str::<Strength>("\"rot13\"").is_err());
    }

    #[test]
    fn suite_lists() {
        let names = |v: Vec<SupportedCipherSuite>| v.iter().map(|s| s.suite()).collect::<Vec<_>>();
        assert_eq!(
            names(server_suites(Strength::Auto)),
            names(vec![
                TLS13_AES_256_GCM_SHA384,
                TLS13_CHACHA20_POLY1305_SHA256,
                TLS13_AES_128_GCM_SHA256
            ])
        );
        assert_eq!(
            names(server_suites(Strength::Aes256)),
            names(vec![TLS13_AES_256_GCM_SHA384])
        );
        assert_eq!(
            names(server_suites(Strength::ChaCha20)),
            names(vec![TLS13_CHACHA20_POLY1305_SHA256])
        );
        assert_eq!(
            names(server_suites(Strength::Aes128)),
            names(vec![TLS13_AES_128_GCM_SHA256])
        );
        let expected_client = if has_aes_hw() {
            vec![
                TLS13_AES_256_GCM_SHA384,
                TLS13_CHACHA20_POLY1305_SHA256,
                TLS13_AES_128_GCM_SHA256,
            ]
        } else {
            vec![
                TLS13_CHACHA20_POLY1305_SHA256,
                TLS13_AES_256_GCM_SHA384,
                TLS13_AES_128_GCM_SHA256,
            ]
        };
        assert_eq!(names(client_suites()), names(expected_client));
    }

    #[tokio::test]
    async fn pinned_handshake_succeeds() {
        let tc = test_cert();
        let pin = Fingerprint::of_der(&tc.cert_der);
        let server = server_config(tc.cert_der, tc.key_der, Strength::Auto).unwrap();
        let (suite, alpn) = handshake(pinned_client_config(pin), server).await.unwrap();
        assert_eq!(suite.version(), &rustls::version::TLS13);
        assert_eq!(alpn.as_deref(), Some(&b"http/1.1"[..]));
    }

    #[tokio::test]
    async fn wrong_pin_is_refused() {
        let tc = test_cert();
        let other = test_cert();
        let wrong = Fingerprint::of_der(&other.cert_der);
        let server = server_config(tc.cert_der, tc.key_der, Strength::Auto).unwrap();
        let err = handshake(pinned_client_config(wrong), server)
            .await
            .unwrap_err();
        assert!(
            err.contains("certificate fingerprint mismatch"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn forced_strength_wins() {
        let tc = test_cert();
        let pin = Fingerprint::of_der(&tc.cert_der);
        for (s, expected) in [
            (Strength::Aes256, TLS13_AES_256_GCM_SHA384),
            (Strength::ChaCha20, TLS13_CHACHA20_POLY1305_SHA256),
            (Strength::Aes128, TLS13_AES_128_GCM_SHA256),
        ] {
            let server = server_config(tc.cert_der.clone(), tc.key_der.clone(), s).unwrap();
            let (suite, _) = handshake(pinned_client_config(pin), server).await.unwrap();
            assert_eq!(suite.suite(), expected.suite(), "strength {s:?}");
        }
    }

    #[tokio::test]
    async fn auto_follows_client_preference() {
        let tc = test_cert();
        let pin = Fingerprint::of_der(&tc.cert_der);
        let server =
            server_config(tc.cert_der.clone(), tc.key_der.clone(), Strength::Auto).unwrap();

        for first in [TLS13_CHACHA20_POLY1305_SHA256, TLS13_AES_128_GCM_SHA256] {
            let mut suites = vec![first];
            suites.extend(
                [
                    TLS13_AES_256_GCM_SHA384,
                    TLS13_CHACHA20_POLY1305_SHA256,
                    TLS13_AES_128_GCM_SHA256,
                ]
                .into_iter()
                .filter(|s| s.suite() != first.suite()),
            );
            let provider = rustls::crypto::CryptoProvider {
                cipher_suites: suites,
                ..rustls::crypto::ring::default_provider()
            };
            let client = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .dangerous()
                .with_custom_certificate_verifier(PinnedVerifier::new(pin))
                .with_no_client_auth();
            let (suite, _) = handshake(Arc::new(client), server.clone()).await.unwrap();
            assert_eq!(suite.suite(), first.suite());
        }
    }

    #[tokio::test]
    async fn verifier_works_over_tls12() {
        let tc = test_cert();
        let pin = Fingerprint::of_der(&tc.cert_der);
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS12])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(tc.cert_der)],
                PrivateKeyDer::try_from(tc.key_der).unwrap(),
            )
            .unwrap();
        let client = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS12])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(PinnedVerifier::new(pin))
            .with_no_client_auth();
        let (suite, _) = handshake(Arc::new(client), Arc::new(server)).await.unwrap();
        assert_eq!(suite.version(), &rustls::version::TLS12);
    }

    /// Serves a fixed cert chain with an arbitrary signing key, bypassing the
    /// cert/key consistency check, to simulate a stolen certificate.
    #[derive(Debug)]
    struct FixedResolver(Arc<rustls::sign::CertifiedKey>);

    impl rustls::server::ResolvesServerCert for FixedResolver {
        fn resolve(
            &self,
            _hello: rustls::server::ClientHello<'_>,
        ) -> Option<Arc<rustls::sign::CertifiedKey>> {
            Some(self.0.clone())
        }
    }

    fn stolen_cert_server(
        version: &'static rustls::SupportedProtocolVersion,
    ) -> (Fingerprint, Arc<rustls::ServerConfig>) {
        let victim = test_cert();
        let attacker = test_cert();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let key = provider
            .key_provider
            .load_private_key(PrivateKeyDer::try_from(attacker.key_der).unwrap())
            .unwrap();
        let ck = rustls::sign::CertifiedKey::new(
            vec![CertificateDer::from(victim.cert_der.clone())],
            key,
        );
        let server = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[version])
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(FixedResolver(Arc::new(ck))));
        (Fingerprint::of_der(&victim.cert_der), Arc::new(server))
    }

    #[tokio::test]
    async fn stolen_cert_without_key_is_refused_tls13() {
        let (pin, server) = stolen_cert_server(&rustls::version::TLS13);
        let err = handshake(pinned_client_config(pin), server)
            .await
            .unwrap_err();
        assert!(err.contains("BadSignature"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn stolen_cert_without_key_is_refused_tls12() {
        let (pin, server) = stolen_cert_server(&rustls::version::TLS12);
        let client = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS12])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(PinnedVerifier::new(pin))
        .with_no_client_auth();
        let err = handshake(Arc::new(client), server).await.unwrap_err();
        assert!(err.contains("BadSignature"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn pinned_client_refuses_tls12_server() {
        let tc = test_cert();
        let pin = Fingerprint::of_der(&tc.cert_der);
        let server = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS12])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(tc.cert_der)],
            PrivateKeyDer::try_from(tc.key_der).unwrap(),
        )
        .unwrap();
        assert!(
            handshake(pinned_client_config(pin), Arc::new(server))
                .await
                .is_err()
        );
    }

    #[test]
    fn server_config_rejects_bad_key() {
        let tc = test_cert();
        assert!(server_config(tc.cert_der, b"not a key".to_vec(), Strength::Auto).is_err());
    }

    /// One in-memory mutual-TLS handshake. Returns the fingerprint of the peer
    /// certificate the client saw (or the client error) and the server result.
    /// The client reads once: TLS 1.3 reports a refused client certificate only
    /// then.
    async fn mutual(
        client: Arc<rustls::ClientConfig>,
        server: Arc<rustls::ServerConfig>,
    ) -> (Result<Fingerprint, String>, Result<(), String>) {
        use tokio::io::AsyncReadExt;
        let (c_io, s_io) = tokio::io::duplex(64 * 1024);
        let name = ServerName::try_from("not-the-collector.invalid").unwrap();
        let connect = TlsConnector::from(client).connect(name, c_io);
        let accept = TlsAcceptor::from(server).accept(s_io);
        let (c, s) = tokio::join!(connect, accept);
        let s = s.map(|_| ()).map_err(|e| e.to_string());
        let mut c = match c {
            Ok(c) => c,
            Err(e) => return (Err(e.to_string()), s),
        };
        let seen = Fingerprint::of_der(&c.get_ref().1.peer_certificates().unwrap()[0]);
        let _ = c.read(&mut [0u8; 1]).await;
        (Ok(seen), s)
    }

    #[tokio::test]
    async fn mutual_pins_succeed() {
        let (c, h) = (test_cert(), test_cert());
        let (fp_c, fp_h) = (
            Fingerprint::of_der(&c.cert_der),
            Fingerprint::of_der(&h.cert_der),
        );
        let server = listener_server_config(c.cert_der, c.key_der, fp_h).unwrap();
        let client =
            dialer_client_config(h.cert_der, h.key_der, Strength::Auto, PeerPin::Pinned(fp_c))
                .unwrap();
        let (seen, srv) = mutual(client.clone(), server.clone()).await;
        assert_eq!(seen, Ok(fp_c));
        assert_eq!(srv, Ok(()));
        let (suite, alpn) = handshake(client, server).await.unwrap();
        assert_eq!(suite.version(), &rustls::version::TLS13);
        assert_eq!(alpn.as_deref(), Some(&b"http/1.1"[..]));
    }

    #[tokio::test]
    async fn first_use_reports_the_collector_cert() {
        let (c, h) = (test_cert(), test_cert());
        let (fp_c, fp_h) = (
            Fingerprint::of_der(&c.cert_der),
            Fingerprint::of_der(&h.cert_der),
        );
        let server = listener_server_config(c.cert_der, c.key_der, fp_h).unwrap();
        let client =
            dialer_client_config(h.cert_der, h.key_der, Strength::Auto, PeerPin::FirstUse).unwrap();
        let (seen, srv) = mutual(client, server).await;
        assert_eq!(seen, Ok(fp_c));
        assert_eq!(srv, Ok(()));
    }

    #[tokio::test]
    async fn wrong_hub_cert_is_refused_by_listener() {
        let (c, h, x) = (test_cert(), test_cert(), test_cert());
        let (fp_c, fp_h) = (
            Fingerprint::of_der(&c.cert_der),
            Fingerprint::of_der(&h.cert_der),
        );
        let server = listener_server_config(c.cert_der, c.key_der, fp_h).unwrap();
        let client =
            dialer_client_config(x.cert_der, x.key_der, Strength::Auto, PeerPin::Pinned(fp_c))
                .unwrap();
        let (_, srv) = mutual(client, server).await;
        let err = srv.unwrap_err();
        assert!(err.contains(MISMATCH_TEXT), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn client_without_cert_is_refused() {
        let (c, h) = (test_cert(), test_cert());
        let (fp_c, fp_h) = (
            Fingerprint::of_der(&c.cert_der),
            Fingerprint::of_der(&h.cert_der),
        );
        let server = listener_server_config(c.cert_der, c.key_der, fp_h).unwrap();
        let (_, srv) = mutual(pinned_client_config(fp_c), server).await;
        assert!(srv.is_err());
    }

    #[tokio::test]
    async fn pinned_dialer_refuses_changed_collector_cert() {
        let (c, h, x) = (test_cert(), test_cert(), test_cert());
        let (fp_x, fp_h) = (
            Fingerprint::of_der(&x.cert_der),
            Fingerprint::of_der(&h.cert_der),
        );
        let server = listener_server_config(c.cert_der, c.key_der, fp_h).unwrap();
        let client =
            dialer_client_config(h.cert_der, h.key_der, Strength::Auto, PeerPin::Pinned(fp_x))
                .unwrap();
        let (seen, _) = mutual(client, server).await;
        let err = seen.unwrap_err();
        assert!(err.contains(MISMATCH_TEXT), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn presented_fingerprint_names_the_refused_cert() {
        let (c, h) = (test_cert(), test_cert());
        let (fp_c, fp_h) = (
            Fingerprint::of_der(&c.cert_der),
            Fingerprint::of_der(&h.cert_der),
        );
        let pinned = Fingerprint::of_der(b"the certificate before the reinstall");
        let server = listener_server_config(c.cert_der, c.key_der, fp_h).unwrap();
        let client = dialer_client_config(
            h.cert_der,
            h.key_der,
            Strength::Auto,
            PeerPin::Pinned(pinned),
        )
        .unwrap();
        let (c_io, s_io) = tokio::io::duplex(64 * 1024);
        let name = ServerName::try_from("loghub-collector").unwrap();
        let connect = TlsConnector::from(client).connect(name, c_io);
        let accept = TlsAcceptor::from(server).accept(s_io);
        let (c, _s) = tokio::join!(connect, accept);
        let err = c.expect_err("pin mismatch");
        assert_eq!(presented_fingerprint(&err), Some(fp_c));
        let other = std::io::Error::other("connection reset");
        assert_eq!(presented_fingerprint(&other), None);
    }

    /// Client-side twin of `FixedResolver`: serves a fixed cert with any key.
    #[derive(Debug)]
    struct FixedClientResolver(Arc<rustls::sign::CertifiedKey>);

    impl rustls::client::ResolvesClientCert for FixedClientResolver {
        fn resolve(
            &self,
            _root_hint_subjects: &[&[u8]],
            _sigschemes: &[SignatureScheme],
        ) -> Option<Arc<rustls::sign::CertifiedKey>> {
            Some(self.0.clone())
        }

        fn has_certs(&self) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn stolen_hub_cert_without_key_is_refused() {
        let (c, h, x) = (test_cert(), test_cert(), test_cert());
        let (fp_c, fp_h) = (
            Fingerprint::of_der(&c.cert_der),
            Fingerprint::of_der(&h.cert_der),
        );
        let server = listener_server_config(c.cert_der, c.key_der, fp_h).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let wrong_key = provider
            .key_provider
            .load_private_key(PrivateKeyDer::try_from(x.key_der).unwrap())
            .unwrap();
        let ck = rustls::sign::CertifiedKey::new(vec![CertificateDer::from(h.cert_der)], wrong_key);
        let client = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(PinnedVerifier::new(fp_c))
            .with_client_cert_resolver(Arc::new(FixedClientResolver(Arc::new(ck))));
        let (_, srv) = mutual(Arc::new(client), server).await;
        let err = srv.unwrap_err();
        assert!(err.contains("BadSignature"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn first_use_still_checks_the_handshake_signature() {
        let (_, server) = stolen_cert_server(&rustls::version::TLS13);
        let h = test_cert();
        let client =
            dialer_client_config(h.cert_der, h.key_der, Strength::Auto, PeerPin::FirstUse).unwrap();
        let (seen, _) = mutual(client, server).await;
        let err = seen.unwrap_err();
        assert!(err.contains("BadSignature"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn forced_strength_wins_when_dialing() {
        let (c, h) = (test_cert(), test_cert());
        let (fp_c, fp_h) = (
            Fingerprint::of_der(&c.cert_der),
            Fingerprint::of_der(&h.cert_der),
        );
        let server = listener_server_config(c.cert_der, c.key_der, fp_h).unwrap();
        for (s, expected) in [
            (Strength::Aes256, TLS13_AES_256_GCM_SHA384),
            (Strength::ChaCha20, TLS13_CHACHA20_POLY1305_SHA256),
            (Strength::Aes128, TLS13_AES_128_GCM_SHA256),
        ] {
            let client = dialer_client_config(
                h.cert_der.clone(),
                h.key_der.clone(),
                s,
                PeerPin::Pinned(fp_c),
            )
            .unwrap();
            let (suite, _) = handshake(client, server.clone()).await.unwrap();
            assert_eq!(suite.suite(), expected.suite(), "strength {s:?}");
        }
    }

    #[tokio::test]
    async fn listener_refuses_tls12() {
        let (c, h) = (test_cert(), test_cert());
        let (fp_c, fp_h) = (
            Fingerprint::of_der(&c.cert_der),
            Fingerprint::of_der(&h.cert_der),
        );
        let server = listener_server_config(c.cert_der, c.key_der, fp_h).unwrap();
        let client = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS12])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(PinnedVerifier::new(fp_c))
        .with_client_auth_cert(
            vec![CertificateDer::from(h.cert_der)],
            PrivateKeyDer::try_from(h.key_der).unwrap(),
        )
        .unwrap();
        let (seen, srv) = mutual(Arc::new(client), server).await;
        assert!(seen.is_err());
        assert!(srv.is_err());
    }
}
