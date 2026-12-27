//! "Forgot password": a temporary password that only someone who can read the
//! hub's log learns. It lives in memory (never the database), works once and
//! expires; the real password keeps working.
//!
//! The one place it is logged is [`log_message`], whose wording the built-in
//! mask rules redact, so a collector shipping the hub's own log back into
//! Loghub does not store it. Never log it anywhere else.

use std::fmt;
use std::net::IpAddr;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use time::OffsetDateTime;

use super::{ClientIp, JsonBody, hash_password, rate_limited, setup};
use crate::now_ms;
use crate::state::AppState;
use crate::store;

/// How long a temporary password works.
pub const TTL: Duration = Duration::from_secs(15 * 60);
/// Minimum gap between two temporary passwords (and between two "already
/// pending" notices), whoever asks, so nobody can flood the log.
pub const COOLDOWN: Duration = Duration::from_secs(60);

/// The pending temporary password, if any.
pub struct PasswordReset {
    ttl: Duration,
    cooldown: Duration,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    last_issued: Option<Instant>,
    last_notice: Option<Instant>,
    pending: Option<Pending>,
}

struct Pending {
    /// Argon2id PHC string.
    hash: String,
    expires: Instant,
    /// Wall-clock times, only for the "already pending" log line.
    issued_ms: i64,
    expires_ms: i64,
}

impl fmt::Debug for Pending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Pending(<redacted>)")
    }
}

impl fmt::Debug for PasswordReset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordReset")
            .field("ttl", &self.ttl)
            .field("cooldown", &self.cooldown)
            .field("pending", &self.lock().pending)
            .finish()
    }
}

impl Default for PasswordReset {
    fn default() -> Self {
        PasswordReset::new(TTL, COOLDOWN)
    }
}

/// What a forgot request gets.
enum Claim<'a> {
    /// Issue a new password.
    Issue(Reservation<'a>),
    /// One is pending and stays. `notice` is its issue and expiry time, at
    /// most once per cooldown.
    Pending { notice: Option<(i64, i64)> },
    /// Inside the cooldown.
    Cooling,
}

/// The claimed right to issue. Dropped without [`set`](Self::set) (hashing
/// failed, or the request went away), it gives the cooldown back.
struct Reservation<'a> {
    reset: &'a PasswordReset,
    previous: Option<Instant>,
    used: bool,
}

impl Reservation<'_> {
    fn set(mut self, hash: String, now: Instant, now_ms: i64) {
        self.used = true;
        self.reset.set(hash, now, now_ms);
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.used {
            self.reset.lock().last_issued = self.previous;
        }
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

    /// How long a temporary password, and a session opened with one, lasts.
    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Decides what a request at `now` gets. An unexpired password is never
    /// replaced, so nobody can cancel the one the owner is about to use.
    fn claim(&self, now: Instant) -> Claim<'_> {
        let mut inner = self.lock();
        let cooling = |t: Option<Instant>| {
            t.is_some_and(|t| now.saturating_duration_since(t) < self.cooldown)
        };
        if let Some((issued, expires)) = inner
            .pending
            .as_ref()
            .filter(|p| now < p.expires)
            .map(|p| (p.issued_ms, p.expires_ms))
        {
            let due = !cooling(inner.last_notice);
            if due {
                inner.last_notice = Some(now);
            }
            return Claim::Pending {
                notice: due.then_some((issued, expires)),
            };
        }
        if cooling(inner.last_issued) {
            return Claim::Cooling;
        }
        let previous = inner.last_issued.replace(now);
        Claim::Issue(Reservation {
            reset: self,
            previous,
            used: false,
        })
    }

    fn set(&self, hash: String, now: Instant, now_ms: i64) {
        let ttl_ms = i64::try_from(self.ttl.as_millis()).unwrap_or(i64::MAX);
        let mut inner = self.lock();
        inner.last_notice = None;
        inner.pending = Some(Pending {
            hash,
            expires: now + self.ttl,
            issued_ms: now_ms,
            expires_ms: now_ms.saturating_add(ttl_ms),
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

/// `HH:MM:SS` (UTC) of a Unix time in milliseconds.
fn clock(ms: i64) -> String {
    OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000)).map_or_else(
        |_| "??:??:??".to_string(),
        |t| format!("{:02}:{:02}:{:02}", t.hour(), t.minute(), t.second()),
    )
}

/// Logged instead of a new password while one is pending. Holds no secret.
fn pending_message(ip: IpAddr, issued_ms: i64, expires_ms: i64) -> String {
    format!(
        "password reset requested from {ip}: a temporary password is already pending \
         (issued {} UTC, valid until {} UTC); use that log line",
        clock(issued_ms),
        clock(expires_ms)
    )
}

#[derive(Deserialize)]
pub(crate) struct ForgotBody {}

/// Public. Answers `{"ok":true}` whether or not a password was issued (no
/// admin yet, one already pending, or inside the cooldown). Only issuing one
/// counts against the caller, in a limiter of its own: asking never locks
/// anyone out of signing in.
pub(crate) async fn forgot(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    JsonBody(ForgotBody {}): JsonBody<ForgotBody>,
) -> Result<Response, Response> {
    let attempt = st.forgot_limiter.attempt(ip).map_err(rate_limited)?;
    match issue(&st, ip).await {
        Ok(true) => {}
        Ok(false) => st.forgot_limiter.forgive(attempt),
        Err(r) => {
            st.forgot_limiter.forgive(attempt);
            return Err(r);
        }
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

/// Logs a new temporary password if one is due; true if it did.
async fn issue(st: &AppState, ip: IpAddr) -> Result<bool, Response> {
    let admin = store::blocking(st.store.clone(), |s| s.admin())
        .await
        .map_err(super::internal)?;
    if admin.is_none() {
        return Ok(false);
    }
    match st.reset.claim(Instant::now()) {
        Claim::Issue(reservation) => {
            let temporary = generate();
            let hash = hash_password(temporary.clone()).await?;
            reservation.set(hash, Instant::now(), now_ms());
            tracing::warn!("{}", log_message(ip, &temporary));
            Ok(true)
        }
        Claim::Pending {
            notice: Some((issued, expires)),
        } => {
            tracing::warn!("{}", pending_message(ip, issued, expires));
            Ok(false)
        }
        Claim::Pending { notice: None } | Claim::Cooling => Ok(false),
    }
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

    fn reservation<'a>(r: &'a PasswordReset, now: Instant) -> Reservation<'a> {
        match r.claim(now) {
            Claim::Issue(res) => res,
            _ => panic!("expected to issue"),
        }
    }

    #[test]
    fn expires_and_works_once() {
        let r = PasswordReset::default();
        let t0 = Instant::now();
        r.set("h".into(), t0, 0);
        assert_eq!(
            r.pending(t0 + TTL - Duration::from_secs(1)),
            Some("h".into())
        );
        assert!(!r.consume("other", t0));
        assert!(!r.consume("h", t0 + TTL));
        assert!(r.consume("h", t0));
        assert!(!r.consume("h", t0));
        r.set("h".into(), t0, 0);
        assert_eq!(r.pending(t0 + TTL), None);
    }

    #[test]
    fn pending_is_kept_and_noticed_once_per_cooldown() {
        let r = PasswordReset::default();
        let t0 = Instant::now();
        reservation(&r, t0).set("h".into(), t0, 1_000);
        let notice = |at| match r.claim(at) {
            Claim::Pending { notice } => notice,
            _ => panic!("expected pending"),
        };
        assert_eq!(notice(t0), Some((1_000, 901_000)));
        assert_eq!(notice(t0 + COOLDOWN - Duration::from_secs(1)), None);
        assert!(notice(t0 + COOLDOWN).is_some());
        assert_eq!(r.pending(t0), Some("h".into()));
        assert!(matches!(r.claim(t0 + TTL), Claim::Issue(_)));
    }

    #[test]
    fn one_issue_per_cooldown_and_a_failed_one_gives_it_back() {
        let r = PasswordReset::default();
        let t0 = Instant::now();
        // Dropped unused, as when hashing fails.
        drop(reservation(&r, t0));
        reservation(&r, t0).set("h".into(), t0, 0);
        r.clear();
        assert!(matches!(
            r.claim(t0 + COOLDOWN - Duration::from_secs(1)),
            Claim::Cooling
        ));
        assert!(matches!(r.claim(t0 + COOLDOWN), Claim::Issue(_)));
    }

    #[test]
    fn debug_hides_the_hash() {
        let r = PasswordReset::default();
        r.set("secret-hash".into(), Instant::now(), 0);
        let shown = format!("{r:?}");
        assert!(shown.contains("<redacted>"), "{shown}");
        assert!(!shown.contains("secret-hash"), "{shown}");
    }

    #[test]
    fn pending_line_holds_times_only() {
        let line = pending_message([192, 0, 2, 1].into(), 3_723_000, 4_623_000);
        assert!(line.contains("issued 01:02:03 UTC, valid until 01:17:03 UTC"));
        assert!(!line.contains("temporary password: "));
    }
}
