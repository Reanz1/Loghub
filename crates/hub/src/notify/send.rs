//! One notification to ntfy or Gotify over HTTP(S).
//!
//! HTTPS is checked against the bundled Mozilla roots, or against one pinned
//! certificate. Errors name a status or a kind only: never the URL, the token
//! or a header.

use std::sync::{Arc, Once};
use std::time::Duration;

use loghub_tls::{Fingerprint, PinnedVerifier};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde_json::json;

use super::{NotifyConfig, Service};

const TIMEOUT: Duration = Duration::from_secs(10);
/// Waits before the second and third attempt.
const BACKOFF: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(4)];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub title: String,
    pub body: String,
    /// Raises the priority.
    pub errors: bool,
    /// About container images; only picks the ntfy tag.
    pub containers: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    #[error("HTTP {0}")]
    Status(u16),
    #[error("timed out")]
    Timeout,
    #[error("cannot connect")]
    Connect,
    #[error("request failed")]
    Failed,
}

impl SendError {
    /// The API error code.
    pub fn code(&self) -> String {
        match self {
            SendError::Status(s) => format!("notify_http_{s}"),
            SendError::Timeout => "notify_timeout".into(),
            SendError::Connect => "notify_connect".into(),
            SendError::Failed => "notify_failed".into(),
        }
    }

    fn retryable(self) -> bool {
        match self {
            SendError::Connect => true,
            // `429` asks for less, so it is not retried.
            SendError::Status(s) => s >= 500,
            SendError::Timeout | SendError::Failed => false,
        }
    }
}

/// An HTTP client trusting the bundled roots, or only `pin`. Parsing the
/// roots costs enough that callers sending often should keep it. A failure is
/// logged once.
pub fn client(pin: Option<Fingerprint>) -> Option<reqwest::Client> {
    let client = build_client(pin);
    if client.is_none() {
        static LOGGED: Once = Once::new();
        LOGGED.call_once(|| tracing::error!("notify: cannot build the HTTP client"));
    }
    client
}

fn build_client(pin: Option<Fingerprint>) -> Option<reqwest::Client> {
    let builder = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
    .ok()?;
    let mut config = match pin {
        Some(pin) => builder
            .dangerous()
            .with_custom_certificate_verifier(PinnedVerifier::new(pin))
            .with_no_client_auth(),
        None => {
            let mut roots = rustls::RootCertStore::empty();
            roots.add_parsable_certificates(
                webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().cloned(),
            );
            builder.with_root_certificates(roots).with_no_client_auth()
        }
    };
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    reqwest::Client::builder()
        .tls_backend_preconfigured(config)
        .timeout(TIMEOUT)
        // The token must not follow a redirect, and no proxy sits between.
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .ok()
}

/// The target of one or more sends. Holds the token: no `Debug`.
pub struct Sender {
    service: Service,
    url: String,
    topic: String,
    token: Option<String>,
    http: Option<reqwest::Client>,
    backoff: Vec<Duration>,
}

impl Sender {
    pub fn new(config: &NotifyConfig, token: Option<String>) -> Sender {
        Sender::with_client(config, token, client(config.fingerprint))
    }

    /// Like [`new`](Self::new) with a client from [`client`] for the same
    /// fingerprint.
    pub fn with_client(
        config: &NotifyConfig,
        token: Option<String>,
        http: Option<reqwest::Client>,
    ) -> Sender {
        Sender {
            service: config.service,
            url: config.url.clone(),
            topic: config.topic.clone(),
            token,
            http,
            backoff: BACKOFF.to_vec(),
        }
    }

    pub fn single_attempt(mut self) -> Sender {
        self.backoff.clear();
        self
    }

    /// Replaces the waits between attempts (one retry per entry).
    pub fn backoff(mut self, waits: &[Duration]) -> Sender {
        self.backoff = waits.to_vec();
        self
    }

    fn request(&self, m: &Message) -> Option<reqwest::RequestBuilder> {
        let http = self.http.as_ref()?;
        match self.service {
            // JSON publishing: the title may hold any UTF-8.
            Service::Ntfy => {
                let mut req = http.post(&self.url).json(&json!({
                    "topic": self.topic,
                    "title": m.title,
                    "message": m.body,
                    "priority": if m.errors { 4 } else { 3 },
                    "tags": [match (m.errors, m.containers) {
                        (true, _) => "warning",
                        (false, true) => "whale",
                        (false, false) => "package",
                    }],
                }));
                if let Some(token) = &self.token {
                    let mut auth = HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
                    auth.set_sensitive(true);
                    req = req.header(AUTHORIZATION, auth);
                }
                Some(req)
            }
            Service::Gotify => {
                let mut key = HeaderValue::from_str(self.token.as_deref()?).ok()?;
                key.set_sensitive(true);
                Some(
                    http.post(format!("{}/message", self.url))
                        .header("X-Gotify-Key", key)
                        .json(&json!({
                            "title": m.title,
                            "message": m.body,
                            "priority": if m.errors { 8 } else { 5 },
                        })),
                )
            }
        }
    }

    async fn attempt(&self, m: &Message) -> Result<(), SendError> {
        let res = self.request(m).ok_or(SendError::Failed)?.send().await;
        match res {
            Ok(r) if r.status().is_success() => Ok(()),
            Ok(r) => Err(SendError::Status(r.status().as_u16())),
            Err(e) if e.is_connect() => Err(SendError::Connect),
            Err(e) if e.is_timeout() => Err(SendError::Timeout),
            Err(_) => Err(SendError::Failed),
        }
    }

    /// Sends `m`, retrying connect errors and `5xx`.
    pub async fn send(&self, m: &Message) -> Result<(), SendError> {
        let mut waits = self.backoff.iter();
        loop {
            match self.attempt(m).await {
                Err(e) if e.retryable() => match waits.next() {
                    Some(&wait) => tokio::time::sleep(wait).await,
                    None => return Err(e),
                },
                done => return done,
            }
        }
    }
}
