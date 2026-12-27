//! "Forgot password": a temporary password that only someone who can read the
//! hub's log learns. It lives in memory (never the database), works once and
//! expires; the real password keeps working.
//!
//! The one place it is logged is [`log_message`], whose wording the built-in
//! mask rules redact, so a collector shipping the hub's own log back into
//! Loghub does not store it. Never log it anywhere else.

use std::net::IpAddr;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use super::{ClientIp, JsonBody, hash_password, rate_limited, setup};
use crate::state::AppState;
use crate::store;

/// How long a temporary password works.
pub const TTL: Duration = Duration::from_secs(15 * 60);
/// Minimum gap between two temporary passwords, whoever asks, so nobody can
/// flood the log.
pub const COOLDOWN: Duration = Duration::from_secs(60);

/// The pending temporary password, if any.
#[derive(Debug)]
pub struct PasswordReset {
    ttl: Duration,
    cooldown: Duration,
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    last_issued: Option<Instant>,
    pending: Option<Pending>,
}

#[derive(Debug)]
struct Pending {
    /// Argon2id PHC string.
    hash: String,
    expires: Instant,
}

impl Default for PasswordReset {
    fn default() -> Self {
        PasswordReset::new(TTL, COOLDOWN)
    }
}

impl PasswordReset {
    pub fn new(ttl: Duration, cooldown: Duration) -> PasswordReset {
        PasswordReset {
            ttl,
            cooldown,
            inner: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Claims the right to issue a new password at `now`; false inside the
    /// cooldown.
    fn claim(&self, now: Instant) -> bool {
        let mut inner = self.lock();
        let cooling = inner
            .last_issued
            .is_some_and(|t| now.saturating_duration_since(t) < self.cooldown);
        if !cooling {
            inner.last_issued = Some(now);
        }
        !cooling
    }

    /// Replaces any pending password.
    fn set(&self, hash: String, now: Instant) {
        self.lock().pending = Some(Pending {
            hash,
            expires: now + self.ttl,
        });
    }

    /// The hash of the pending, unexpired password.
    pub(crate) fn pending(&self, now: Instant) -> Option<String> {
        let mut inner = self.lock();
        if inner.pending.as_ref().is_some_and(|p| now >= p.expires) {
            inner.pending = None;
        }
        inner.pending.as_ref().map(|p| p.hash.clone())
    }

    /// Uses up the pending password `hash`. True for exactly one caller.
    pub(crate) fn consume(&self, hash: &str, now: Instant) -> bool {
        let mut inner = self.lock();
        let ours = inner
            .pending
            .as_ref()
            .is_some_and(|p| p.hash == hash && now < p.expires);
        if ours {
            inner.pending = None;
        }
        ours
    }

    /// Forgets the pending password.
    pub(crate) fn clear(&self) {
        self.lock().pending = None;
    }
}

/// A new random `XXXX-XXXX-XXXX` temporary password.
fn generate() -> String {
    let (a, b) = (setup::generate_code(), setup::generate_code());
    format!("{a}-{}", &b[..4])
}

/// What a typed temporary password is compared as: like the setup code, it
/// may be lowercase or padded with spaces.
pub(crate) fn normalize(given: &str) -> String {
    given.trim().to_ascii_uppercase()
}

/// The log line carrying a temporary password. `password: <value>` is what
/// the built-in mask rules redact; a test in `tests/password_reset.rs` holds
/// it to that.
fn log_message(ip: IpAddr, temporary: &str) -> String {
    format!(
        "password reset requested from {ip}: temporary password: {temporary} \
         (works once, for 15 minutes; ignore this if it wasn't you)"
    )
}

#[derive(Deserialize)]
pub(crate) struct ForgotBody {}

/// Public. Answers `{"ok":true}` whether or not a password was issued (no
/// admin yet, or inside the cooldown). Each call counts against the caller's
/// login attempts.
pub(crate) async fn forgot(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    JsonBody(ForgotBody {}): JsonBody<ForgotBody>,
) -> Result<Response, Response> {
    // Never forgiven: asking is what is being limited.
    let _attempt = st.limiter.attempt(ip).map_err(rate_limited)?;
    let admin = store::blocking(st.store.clone(), |s| s.admin())
        .await
        .map_err(super::internal)?;
    let now = Instant::now();
    if admin.is_some() && st.reset.claim(now) {
        let temporary = generate();
        let hash = hash_password(temporary.clone()).await?;
        st.reset.set(hash, Instant::now());
        tracing::warn!("{}", log_message(ip, &temporary));
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape() {
        for _ in 0..50 {
            let p = generate();
            assert_eq!(p.len(), 14, "{p}");
            for (i, b) in p.bytes().enumerate() {
                if i == 4 || i == 9 {
                    assert_eq!(b, b'-');
                } else {
                    assert!(setup::ALPHABET.contains(&b), "{p}");
                }
            }
        }
    }

    #[test]
    fn expires_and_works_once() {
        let r = PasswordReset::default();
        let t0 = Instant::now();
        r.set("h".into(), t0);
        assert_eq!(
            r.pending(t0 + TTL - Duration::from_secs(1)),
            Some("h".into())
        );
        assert!(!r.consume("other", t0));
        assert!(!r.consume("h", t0 + TTL));
        assert!(r.consume("h", t0));
        assert!(!r.consume("h", t0));
        r.set("h".into(), t0);
        assert_eq!(r.pending(t0 + TTL), None);
    }

    #[test]
    fn one_issue_per_cooldown() {
        let r = PasswordReset::default();
        let t0 = Instant::now();
        assert!(r.claim(t0));
        assert!(!r.claim(t0 + COOLDOWN - Duration::from_secs(1)));
        assert!(r.claim(t0 + COOLDOWN));
    }
}
