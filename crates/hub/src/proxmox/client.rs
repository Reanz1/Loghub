//! Read-only Proxmox VE API client with certificate pinning.
//!
//! Proxmox ships a self-signed certificate, so the client never uses a CA
//! store. With a pin it trusts only that leaf. Without one it fails every
//! handshake but records the presented fingerprint
//! ([`ProxmoxError::Untrusted`]) so the owner can approve it (trust on first
//! use). An unpinned certificate is never accepted.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use loghub_tls::{Fingerprint, PinnedVerifier};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, DigitallySignedStruct, Error as TlsError, OtherError, SignatureScheme,
};
use serde::Deserialize;
use url::Url;

use crate::store::{GuestKind, ProxmoxGuest};

/// Request timeout, connect included.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest accepted response body.
const MAX_BODY: usize = 8 << 20;
/// Text carried by the pinned verifier's mismatch error.
const MISMATCH_TEXT: &str = "certificate fingerprint mismatch";

/// Why a Proxmox call failed. `Display` is short, fixed, secret-free text:
/// the poller stores it in `proxmox_status`, `GET /api/v1/settings/proxmox`
/// returns it as `status.last_error`, and Settings -> Sources shows it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProxmoxError {
    #[error("unauthorized: check token id and secret")]
    Unauthorized,
    #[error("HTTP status {0}")]
    Http(u16),
    #[error("certificate fingerprint does not match the pinned one")]
    PinMismatch,
    #[error("certificate is not trusted yet")]
    Untrusted { fingerprint: Fingerprint },
    #[error("unreachable: {0}")]
    Unreachable(String),
    #[error("unexpected response from Proxmox")]
    BadResponse,
    #[error("stored Proxmox settings are unusable")]
    BadConfig,
}

/// A guest with the raw memory figures behind its percentages.
#[derive(Debug, Clone, PartialEq)]
pub struct GuestInfo {
    pub guest: ProxmoxGuest,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
}

/// Records the presented leaf fingerprint. With an inner [`PinnedVerifier`]
/// it then enforces the pin; without one it always refuses.
#[derive(Debug)]
struct CaptureVerifier {
    inner: Option<Arc<PinnedVerifier>>,
    algs: WebPkiSupportedAlgorithms,
    seen: Arc<Mutex<Option<Fingerprint>>>,
}

#[derive(Debug)]
struct NotYetTrusted;

impl fmt::Display for NotYetTrusted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("certificate not pinned")
    }
}

impl std::error::Error for NotYetTrusted {}

impl ServerCertVerifier for CaptureVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        *self.seen.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Fingerprint::of_der(end_entity));
        match &self.inner {
            Some(pinned) => pinned.verify_server_cert(
                end_entity,
                intermediates,
                server_name,
                ocsp_response,
                now,
            ),
            None => Err(TlsError::InvalidCertificate(CertificateError::Other(
                OtherError(Arc::new(NotYetTrusted)),
            ))),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// Proxmox API client. Build one per poll or test; it holds no session.
pub struct ProxmoxClient {
    base_url: Url,
    /// Full `Authorization` header value. Never printed.
    auth: String,
    pin: Option<Fingerprint>,
    seen: Arc<Mutex<Option<Fingerprint>>>,
    http: Option<reqwest::Client>,
}

impl fmt::Debug for ProxmoxClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxmoxClient")
            .field("base_url", &self.base_url.as_str())
            .field("pin", &self.pin)
            .finish_non_exhaustive()
    }
}

fn build_http(
    pin: Option<Fingerprint>,
    seen: Arc<Mutex<Option<Fingerprint>>>,
) -> Option<reqwest::Client> {
    let provider = rustls::crypto::ring::default_provider();
    let algs = provider.signature_verification_algorithms;
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(CaptureVerifier {
            inner: pin.map(PinnedVerifier::new),
            algs,
            seen,
        }))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    reqwest::Client::builder()
        .tls_backend_preconfigured(config)
        .timeout(REQUEST_TIMEOUT)
        // The token must not follow a redirect, and no proxy sits between.
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .ok()
}

impl ProxmoxClient {
    /// `token_id` is `user@realm!name`. With `pin == None` every call fails
    /// with [`ProxmoxError::Untrusted`] after recording the fingerprint.
    pub fn new(
        base_url: Url,
        token_id: String,
        token_secret: String,
        pin: Option<Fingerprint>,
    ) -> ProxmoxClient {
        let seen = Arc::new(Mutex::new(None));
        ProxmoxClient {
            base_url,
            auth: format!("PVEAPIToken={token_id}={token_secret}"),
            pin,
            http: build_http(pin, seen.clone()),
            seen,
        }
    }

    /// Leaf fingerprint presented in the most recent handshake, if any.
    pub fn seen_fingerprint(&self) -> Option<Fingerprint> {
        *self.seen.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Guests (VMs and containers) from `cluster/resources?type=vm`.
    pub async fn list_guests(&self) -> Result<Vec<ProxmoxGuest>, ProxmoxError> {
        Ok(self
            .list_resources()
            .await?
            .into_iter()
            .map(|g| g.guest)
            .collect())
    }

    /// Like [`list_guests`](Self::list_guests), with raw memory figures.
    pub async fn list_resources(&self) -> Result<Vec<GuestInfo>, ProxmoxError> {
        let http = self
            .http
            .as_ref()
            .ok_or_else(|| ProxmoxError::Unreachable("TLS setup failed".into()))?;
        let mut url = self.base_url.clone();
        url.set_path("/api2/json/cluster/resources");
        url.set_query(Some("type=vm"));
        url.set_fragment(None);
        *self.seen.lock().unwrap_or_else(|e| e.into_inner()) = None;

        let res = http
            .get(url)
            .header(reqwest::header::AUTHORIZATION, &self.auth)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| self.classify(&e))?;
        let status = res.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(ProxmoxError::Unauthorized);
        }
        if !status.is_success() {
            return Err(ProxmoxError::Http(status.as_u16()));
        }
        if res.content_length().is_some_and(|n| n > MAX_BODY as u64) {
            return Err(ProxmoxError::BadResponse);
        }
        let body = res.bytes().await.map_err(|e| self.classify(&e))?;
        if body.len() > MAX_BODY {
            return Err(ProxmoxError::BadResponse);
        }
        parse_resources(&body)
    }

    fn classify(&self, e: &reqwest::Error) -> ProxmoxError {
        let mut chain = String::new();
        let mut cur: Option<&dyn std::error::Error> = Some(e);
        while let Some(err) = cur {
            chain.push_str(&err.to_string());
            chain.push(' ');
            cur = err.source();
        }
        if self.pin.is_none()
            && let Some(fingerprint) = self.seen_fingerprint()
        {
            return ProxmoxError::Untrusted { fingerprint };
        }
        if chain.contains(MISMATCH_TEXT) {
            return ProxmoxError::PinMismatch;
        }
        if e.is_timeout() {
            ProxmoxError::Unreachable("timed out".into())
        } else if e.is_connect() {
            ProxmoxError::Unreachable("connection failed".into())
        } else {
            ProxmoxError::Unreachable("request failed".into())
        }
    }
}

#[derive(Deserialize)]
struct Envelope {
    data: Vec<Resource>,
}

#[derive(Deserialize)]
struct Resource {
    #[serde(rename = "type")]
    kind: String,
    node: Option<String>,
    vmid: Option<u32>,
    name: Option<String>,
    status: Option<String>,
    cpu: Option<f64>,
    mem: Option<u64>,
    maxmem: Option<u64>,
    /// 0/1 in practice; accept booleans too.
    template: Option<serde_json::Value>,
}

fn is_template(v: &Option<serde_json::Value>) -> bool {
    match v {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        _ => false,
    }
}

/// Parses a `cluster/resources?type=vm` response body. Resources that are
/// not `qemu`/`lxc` guests, and templates, are skipped. Stopped guests carry
/// no CPU or memory percentages.
pub fn parse_resources(body: &[u8]) -> Result<Vec<GuestInfo>, ProxmoxError> {
    let env: Envelope = serde_json::from_slice(body).map_err(|_| ProxmoxError::BadResponse)?;
    let mut out = Vec::new();
    for r in env.data {
        let kind = match r.kind.as_str() {
            "qemu" => GuestKind::Qemu,
            "lxc" => GuestKind::Lxc,
            _ => continue,
        };
        if is_template(&r.template) {
            continue;
        }
        let (Some(node), Some(vmid)) = (r.node, r.vmid) else {
            continue;
        };
        let status = r.status.unwrap_or_default();
        let running = status == "running";
        let (mem, maxmem) = (r.mem.unwrap_or(0), r.maxmem.unwrap_or(0));
        let cpu_pct = r
            .cpu
            .filter(|_| running)
            .map(|c| (c * 100.0).clamp(0.0, 100.0) as f32);
        let mem_pct = (running && maxmem > 0 && r.mem.is_some())
            .then(|| (mem as f64 / maxmem as f64 * 100.0).clamp(0.0, 100.0) as f32);
        out.push(GuestInfo {
            guest: ProxmoxGuest {
                node,
                vmid,
                kind,
                name: r.name.unwrap_or_else(|| vmid.to_string()),
                status,
                cpu_pct,
                mem_pct,
            },
            mem_used_bytes: mem,
            mem_total_bytes: maxmem,
        });
    }
    Ok(out)
}
