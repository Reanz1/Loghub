//! In-memory limiter for password and setup-code guessing, keyed by client IP.
//!
//! An attempt is recorded as a failure up front (so parallel requests cannot
//! slip past the limit) and forgiven when it turns out not to be a failed
//! guess. Callers that must not count in-flight requests (API bearer tokens)
//! use [`LoginLimiter::check`] then [`LoginLimiter::fail`] instead.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Failures allowed per window; the next attempt is refused.
pub const MAX_FAILURES: usize = 5;
pub const WINDOW: Duration = Duration::from_secs(15 * 60);
/// Most tracked clients; when full, the least recently failing is evicted.
pub const MAX_BUCKETS: usize = 10_000;
/// Minimum gap between full sweeps of stale buckets.
const SWEEP_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub struct LoginLimiter {
    inner: Mutex<Inner>,
    max_buckets: usize,
}

#[derive(Debug, Default)]
struct Inner {
    buckets: HashMap<IpAddr, VecDeque<Instant>>,
    last_sweep: Option<Instant>,
}

impl Default for LoginLimiter {
    fn default() -> Self {
        LoginLimiter::with_max_buckets(MAX_BUCKETS)
    }
}

fn prune(q: &mut VecDeque<Instant>, now: Instant) {
    while q
        .front()
        .is_some_and(|&t| now.saturating_duration_since(t) >= WINDOW)
    {
        q.pop_front();
    }
}

/// How long until a pruned bucket `q` allows another attempt (at least one
/// second), or `None` if it allows one now.
fn wait(q: &VecDeque<Instant>, now: Instant) -> Option<Duration> {
    if q.len() < MAX_FAILURES {
        return None;
    }
    let oldest = q[0];
    let wait = (oldest + WINDOW).saturating_duration_since(now);
    let secs = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    Some(Duration::from_secs(secs.max(1)))
}

impl Inner {
    fn sweep(&mut self, now: Instant) {
        self.buckets.retain(|_, q| {
            prune(q, now);
            !q.is_empty()
        });
        self.last_sweep = Some(now);
    }
}

/// Proof of a recorded attempt; pass it to [`LoginLimiter::forgive`].
#[derive(Debug)]
#[must_use]
pub struct Attempt {
    key: IpAddr,
    at: Instant,
}

/// IPv6 clients usually control a whole /64, so they share one bucket.
fn key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let s = v6.segments();
                IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
            }
        },
    }
}

impl LoginLimiter {
    pub fn new() -> LoginLimiter {
        LoginLimiter::default()
    }

    /// A limiter tracking at most `max_buckets` clients (at least one).
    pub fn with_max_buckets(max_buckets: usize) -> LoginLimiter {
        LoginLimiter {
            inner: Mutex::new(Inner::default()),
            max_buckets: max_buckets.max(1),
        }
    }

    /// Records an attempt from `ip`, or returns how long until the next one
    /// is allowed (at least one second).
    pub fn attempt(&self, ip: IpAddr) -> Result<Attempt, Duration> {
        self.attempt_at(ip, Instant::now())
    }

    pub fn attempt_at(&self, ip: IpAddr, now: Instant) -> Result<Attempt, Duration> {
        let key = key(ip);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let q = self.bucket(&mut inner, key, now);
        if let Some(wait) = wait(q, now) {
            return Err(wait);
        }
        q.push_back(now);
        Ok(Attempt { key, at: now })
    }

    /// Like [`attempt`](Self::attempt) but records nothing: for checks whose
    /// outcome is only known later, reported with [`fail`](Self::fail).
    pub fn check(&self, ip: IpAddr) -> Result<(), Duration> {
        self.check_at(ip, Instant::now())
    }

    pub fn check_at(&self, ip: IpAddr, now: Instant) -> Result<(), Duration> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match inner.buckets.get_mut(&key(ip)) {
            Some(q) => {
                prune(q, now);
                wait(q, now).map_or(Ok(()), Err)
            }
            None => Ok(()),
        }
    }

    /// Records a failure from `ip`.
    pub fn fail(&self, ip: IpAddr) {
        self.fail_at(ip, Instant::now());
    }

    pub fn fail_at(&self, ip: IpAddr, now: Instant) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.bucket(&mut inner, key(ip), now).push_back(now);
    }

    /// The pruned bucket for `key`, created if needed. Sweeps stale buckets
    /// at most once per [`SWEEP_EVERY`] and evicts when at the cap.
    fn bucket<'a>(
        &self,
        inner: &'a mut Inner,
        key: IpAddr,
        now: Instant,
    ) -> &'a mut VecDeque<Instant> {
        if inner
            .last_sweep
            .is_none_or(|t| now.saturating_duration_since(t) >= SWEEP_EVERY)
        {
            inner.sweep(now);
        }
        if !inner.buckets.contains_key(&key) && inner.buckets.len() >= self.max_buckets {
            inner.sweep(now);
            if inner.buckets.len() >= self.max_buckets {
                let victim = inner
                    .buckets
                    .iter()
                    .min_by_key(|(_, q)| q.back().copied())
                    .map(|(k, _)| *k);
                if let Some(v) = victim {
                    inner.buckets.remove(&v);
                }
            }
        }
        let q = inner.buckets.entry(key).or_default();
        prune(q, now);
        q
    }

    /// Removes the failure recorded by `attempt` (it was not a failed guess).
    pub fn forgive(&self, attempt: Attempt) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(q) = inner.buckets.get_mut(&attempt.key) {
            if let Some(i) = q.iter().rposition(|&t| t == attempt.at) {
                q.remove(i);
            }
            if q.is_empty() {
                inner.buckets.remove(&attempt.key);
            }
        }
    }

    #[cfg(test)]
    fn buckets(&self) -> usize {
        self.inner.lock().unwrap().buckets.len()
    }

    #[cfg(test)]
    fn has(&self, ip: IpAddr) -> bool {
        self.inner.lock().unwrap().buckets.contains_key(&key(ip))
    }

    #[cfg(test)]
    fn len_of(&self, ip: IpAddr) -> usize {
        self.inner
            .lock()
            .unwrap()
            .buckets
            .get(&key(ip))
            .map_or(0, VecDeque::len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 1));
    const B: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 2));

    #[test]
    fn sixth_refused_until_oldest_leaves_window() {
        let l = LoginLimiter::new();
        let t0 = Instant::now();
        for i in 0..5 {
            let _ = l.attempt_at(A, t0 + Duration::from_secs(i * 60)).unwrap();
        }
        let wait = l.attempt_at(A, t0 + Duration::from_secs(300)).unwrap_err();
        assert_eq!(wait, Duration::from_secs(600));
        // Other IPs are independent.
        let _ = l.attempt_at(B, t0 + Duration::from_secs(300)).unwrap();
        // Once the oldest failure is 15 min old, one more attempt is allowed.
        let _ = l.attempt_at(A, t0 + WINDOW).unwrap();
        assert!(l.attempt_at(A, t0 + WINDOW).is_err());
    }

    #[test]
    fn retry_after_rounds_up_to_at_least_one_second() {
        let l = LoginLimiter::new();
        let t0 = Instant::now();
        for _ in 0..5 {
            let _ = l.attempt_at(A, t0).unwrap();
        }
        let near = t0 + WINDOW - Duration::from_millis(1);
        assert_eq!(l.attempt_at(A, near).unwrap_err(), Duration::from_secs(1));
        let mid = t0 + Duration::from_millis(1500);
        assert_eq!(
            l.attempt_at(A, mid).unwrap_err(),
            Duration::from_secs(WINDOW.as_secs() - 1)
        );
    }

    #[test]
    fn forgive_removes_only_that_attempt() {
        let l = LoginLimiter::new();
        let t0 = Instant::now();
        for i in 0..4 {
            let _ = l.attempt_at(A, t0 + Duration::from_secs(i)).unwrap();
        }
        let ok = l.attempt_at(A, t0 + Duration::from_secs(10)).unwrap();
        l.forgive(ok);
        let _ = l.attempt_at(A, t0 + Duration::from_secs(11)).unwrap();
        assert!(l.attempt_at(A, t0 + Duration::from_secs(12)).is_err());
    }

    const C: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 3));
    const D: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 4));

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn full_sweep_at_most_once_per_minute() {
        let l = LoginLimiter::new();
        let t0 = Instant::now();
        let _ = l.attempt_at(A, t0).unwrap();
        // Sweeps (nothing stale yet) and restarts the sweep clock.
        let _ = l.attempt_at(C, t0 + WINDOW - secs(10)).unwrap();
        // A is stale now, but the last sweep was only 11 s ago.
        let _ = l.attempt_at(B, t0 + WINDOW + secs(1)).unwrap();
        assert!(l.has(A));
        assert_eq!(l.buckets(), 3);
        // A minute after the last sweep, the next check sweeps A away.
        let _ = l.attempt_at(B, t0 + WINDOW + secs(51)).unwrap();
        assert!(!l.has(A));
        assert_eq!(l.buckets(), 2);
    }

    #[test]
    fn current_bucket_pruned_on_every_check() {
        let l = LoginLimiter::new();
        let t0 = Instant::now();
        for _ in 0..5 {
            let _ = l.attempt_at(A, t0).unwrap();
        }
        let _ = l.attempt_at(B, t0 + WINDOW - secs(5)).unwrap();
        // No full sweep is due, but A's own stale entries are dropped.
        let _ = l.attempt_at(A, t0 + WINDOW).unwrap();
        assert_eq!(l.len_of(A), 1);
    }

    #[test]
    fn bucket_cap_evicts_oldest_newest_entry() {
        let l = LoginLimiter::with_max_buckets(3);
        let t0 = Instant::now();
        let _ = l.attempt_at(A, t0).unwrap();
        let _ = l.attempt_at(B, t0 + secs(1)).unwrap();
        let _ = l.attempt_at(C, t0 + secs(2)).unwrap();
        // A is refreshed, so B now has the oldest newest entry.
        let _ = l.attempt_at(A, t0 + secs(3)).unwrap();
        let _ = l.attempt_at(D, t0 + secs(4)).unwrap();
        assert_eq!(l.buckets(), 3);
        assert!(l.has(A) && l.has(C) && l.has(D));
        assert!(!l.has(B));
        // Existing keys never trigger eviction.
        let _ = l.attempt_at(C, t0 + secs(5)).unwrap();
        assert_eq!(l.buckets(), 3);
        assert!(l.has(A));
    }

    #[test]
    fn check_does_not_record_and_fail_does() {
        let l = LoginLimiter::new();
        let t0 = Instant::now();
        for _ in 0..10 {
            l.check_at(A, t0).unwrap();
        }
        assert!(!l.has(A));
        for i in 0..5 {
            l.check_at(A, t0 + secs(i)).unwrap();
            l.fail_at(A, t0 + secs(i));
        }
        assert_eq!(l.check_at(A, t0 + secs(5)).unwrap_err(), secs(895));
        // Shares buckets with `attempt`.
        assert!(l.attempt_at(A, t0 + secs(5)).is_err());
        assert!(l.check_at(B, t0 + secs(5)).is_ok());
        assert!(l.check_at(A, t0 + WINDOW).is_ok());
    }

    #[test]
    fn fail_respects_bucket_cap() {
        let l = LoginLimiter::with_max_buckets(2);
        let t0 = Instant::now();
        l.fail_at(A, t0);
        l.fail_at(B, t0 + secs(1));
        l.fail_at(C, t0 + secs(2));
        assert_eq!(l.buckets(), 2);
        assert!(!l.has(A));
    }

    #[test]
    fn default_cap_is_10k() {
        assert_eq!(LoginLimiter::new().max_buckets, MAX_BUCKETS);
        assert_eq!(MAX_BUCKETS, 10_000);
    }

    #[test]
    fn ipv6_shares_a_slash_64() {
        let l = LoginLimiter::new();
        let t0 = Instant::now();
        for i in 0..5u16 {
            let ip: IpAddr = Ipv6Addr::new(0x2001, 0xdb8, 1, 2, i, i, i, i).into();
            let _ = l.attempt_at(ip, t0).unwrap();
        }
        let other_host: IpAddr = Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 9, 9, 9, 9).into();
        assert!(l.attempt_at(other_host, t0).is_err());
        let other_net: IpAddr = Ipv6Addr::new(0x2001, 0xdb8, 1, 3, 0, 0, 0, 1).into();
        assert!(l.attempt_at(other_net, t0).is_ok());
        let mapped: IpAddr = std::net::Ipv4Addr::new(192, 0, 2, 1)
            .to_ipv6_mapped()
            .into();
        assert_eq!(key(mapped), A);
    }
}
