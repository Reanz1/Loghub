//! Shared state handed to every HTTP handler.

use std::sync::{Arc, Mutex};

use loghub_tls::Fingerprint;
use tokio::sync::broadcast;
use url::Url;

use crate::auth::api_auth::TokenTouches;
use crate::auth::ratelimit::LoginLimiter;
use crate::auth::reset::PasswordReset;
use crate::auth::setup;
use crate::crypto::secretbox::SecretBox;
use crate::crypto::tls::ServerTls;
use crate::dialer::Dialer;
use crate::history::History;
use crate::ingest::{LiveEvent, Registry};
use crate::store::{self, Store};

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<dyn Store>,
    pub secrets: Arc<SecretBox>,
    /// One-time setup code; `Some` only while no admin exists.
    pub setup_code: Arc<Mutex<Option<String>>>,
    pub limiter: Arc<LoginLimiter>,
    /// Temporary passwords issued, per client IP; separate from `limiter` so
    /// asking never blocks signing in.
    pub forgot_limiter: Arc<LoginLimiter>,
    /// The pending "forgot password" temporary password; memory only.
    pub reset: Arc<PasswordReset>,
    /// Failed API bearer tokens, per client IP; separate from `limiter`.
    pub api_limiter: Arc<LoginLimiter>,
    /// Last `last_used_ms` write per API token.
    pub api_touches: Arc<TokenTouches>,
    /// The hub summary shared by every SSE stream.
    pub summary_cache: Arc<crate::api::stream::SummaryCache>,
    /// Open SSE stream counts, for the stream caps.
    pub streams: Arc<crate::api::stream::StreamSlots>,
    /// The `api` setting (CORS origins, Prometheus switch) in memory.
    pub api_settings: Arc<crate::api::settings::ApiSettingsCache>,
    pub tls_fingerprint: Fingerprint,
    pub public_url: Option<Url>,
    /// Stored lines, metrics and inventory changes. Publish with
    /// [`publish`](Self::publish); publishers never block; lagging
    /// subscribers see `RecvError::Lagged`.
    pub live: broadcast::Sender<LiveEvent>,
    /// One hour of CPU/RAM samples, fed by [`crate::history::spawn`].
    pub history: Arc<History>,
    /// Live collector connections.
    pub registry: Arc<Registry>,
    /// The serving TLS config, reloaded when the strength setting changes.
    /// `None` when not serving TLS (router-only tests).
    pub server_tls: Option<Arc<ServerTls>>,
    /// Link status of listen-mode collectors; [`Dialer::poke`] after
    /// enrolling a collector in listen mode, changing a collector's address
    /// or deleting one.
    pub dialer: Arc<Dialer>,
}

/// Capacity of [`AppState::live`].
pub const LIVE_CAPACITY: usize = 4096;

impl AppState {
    /// Builds the state. While no admin exists a fresh setup code is
    /// generated; read it with [`current_setup_code`](Self::current_setup_code).
    pub fn new(
        store: Arc<dyn Store>,
        secrets: SecretBox,
        tls_fingerprint: Fingerprint,
        public_url: Option<Url>,
    ) -> store::Result<AppState> {
        let code = match store.admin()? {
            None => Some(setup::generate_code()),
            Some(_) => None,
        };
        Ok(AppState {
            store,
            secrets: Arc::new(secrets),
            setup_code: Arc::new(Mutex::new(code)),
            limiter: Arc::new(LoginLimiter::new()),
            forgot_limiter: Arc::new(LoginLimiter::new()),
            reset: Arc::default(),
            api_limiter: Arc::new(LoginLimiter::new()),
            api_touches: Arc::new(TokenTouches::default()),
            summary_cache: Arc::new(crate::api::stream::SummaryCache::default()),
            streams: Arc::new(crate::api::stream::StreamSlots::default()),
            api_settings: Arc::default(),
            tls_fingerprint,
            public_url,
            live: broadcast::channel(LIVE_CAPACITY).0,
            history: Arc::new(History::new()),
            registry: Arc::new(Registry::new()),
            server_tls: None,
            dialer: Arc::new(Dialer::new()),
        })
    }

    /// Sends `ev` to every [`live`](Self::live) subscriber. A change that can
    /// alter the summary (metrics, inventory) first bumps the summary
    /// generation, once per event, so SSE streams can share one build.
    pub fn publish(&self, ev: LiveEvent) {
        if !matches!(ev, LiveEvent::Lines { .. }) {
            self.summary_cache.bump();
        }
        // Non-blocking; an error only means nobody is listening.
        let _ = self.live.send(ev);
    }

    /// The setup code, if setup is still pending. The binary prints it once
    /// to stderr as `loghub: setup code: XXXX-XXXX`; never log it elsewhere.
    pub fn current_setup_code(&self) -> Option<String> {
        self.setup_code
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Forgets the setup code: setup is over, so it must not stay usable.
    pub(crate) fn clear_setup_code(&self) {
        *self.setup_code.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Test helper: random in-memory secret key and a dummy TLS fingerprint.
    pub fn for_tests(store: Arc<dyn Store>) -> AppState {
        use base64::Engine;
        let mut key = [0u8; 32];
        rand::fill(&mut key);
        let key = base64::engine::general_purpose::STANDARD.encode(key);
        // With an env value set, `from_env_value` never touches the directory.
        let secrets = SecretBox::from_env_value(Some(&key), std::path::Path::new("/nonexistent"))
            .expect("valid test key");
        AppState::new(store, secrets, Fingerprint::of_der(b"loghub-test"), None)
            .expect("store readable")
    }
}
