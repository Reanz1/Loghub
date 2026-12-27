//! Live collector connections.
//!
//! One live connection per collector. A new connection starts *pending*: it
//! receives config pushes and is closed by [`Registry::kick`], but it does
//! not displace the current one. It is *promoted* by its first data message
//! (anything after `Hello`) or after [`PROMOTE_AFTER`] without closing;
//! promotion closes every other connection of that collector. A `probe`
//! (Hello, Welcome, close) therefore never kicks the running collector, while
//! a restarted collector replaces its stale predecessor within a second.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use loghub_proto::CollectorConfig;
use tokio::sync::mpsc;

use crate::store::{CollectorId, HostId};

/// A pending connection still open after this long is promoted.
pub const PROMOTE_AFTER: Duration = Duration::from_secs(1);
/// Connections kept per collector; beyond this the oldest pending one is
/// closed (the promoted one never is).
const MAX_PER_COLLECTOR: usize = 4;
/// Most container updates one host can have reported per [`UPDATE_WINDOW`].
pub const MAX_UPDATES_PER_HOST: usize = 50;
pub const UPDATE_WINDOW: Duration = Duration::from_secs(15 * 60);

/// What the hub knows about a live (promoted) connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnInfo {
    /// Collector version from its `Hello`.
    pub version: String,
    /// TLS cipher suite reported in `Hello`.
    pub cipher: String,
    pub connected_ms: i64,
    /// Lines the collector reported as dropped on this connection.
    pub dropped: u64,
}

/// Orders sent from the registry to a connection task.
#[derive(Debug)]
pub enum Control {
    Config(CollectorConfig),
    /// Close the socket with a close frame; the reason is for the peer.
    Close(&'static str),
}

struct Conn {
    conn_id: u64,
    promoted: bool,
    info: ConnInfo,
    tx: mpsc::UnboundedSender<Control>,
}

impl Conn {
    fn close(&self, reason: &'static str) {
        // The task may already be gone; nothing to do then.
        let _ = self.tx.send(Control::Close(reason));
    }
}

/// Handed to the connection task by [`Registry::connect`].
pub struct Registration {
    pub conn_id: u64,
    pub rx: mpsc::UnboundedReceiver<Control>,
}

#[derive(Default)]
pub struct Registry {
    conns: Mutex<HashMap<CollectorId, Vec<Conn>>>,
    next_id: AtomicU64,
    /// When each host's recent container updates were accepted. Per host, so
    /// reconnecting does not reset it.
    updates: Mutex<HashMap<HostId, VecDeque<Instant>>>,
}

impl Registry {
    pub fn new() -> Registry {
        Registry::default()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<CollectorId, Vec<Conn>>> {
        self.conns.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Registers a new pending connection.
    pub fn connect(
        &self,
        id: &CollectorId,
        version: &str,
        cipher: &str,
        connected_ms: i64,
    ) -> Registration {
        let conn_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::unbounded_channel();
        let mut map = self.lock();
        let list = map.entry(id.clone()).or_default();
        // Evict the oldest pending connection, never the live one.
        while list.len() >= MAX_PER_COLLECTOR {
            let Some(i) = list.iter().position(|c| !c.promoted) else {
                break;
            };
            list.remove(i).close("too many connections");
        }
        list.push(Conn {
            conn_id,
            promoted: false,
            info: ConnInfo {
                version: version.to_string(),
                cipher: cipher.to_string(),
                connected_ms,
                dropped: 0,
            },
            tx,
        });
        Registration { conn_id, rx }
    }

    /// Makes `conn_id` the collector's live connection and closes the others.
    pub fn promote(&self, id: &CollectorId, conn_id: u64) {
        let mut map = self.lock();
        let Some(list) = map.get_mut(id) else {
            return;
        };
        if !list.iter().any(|c| c.conn_id == conn_id) {
            return; // already kicked
        }
        list.retain_mut(|c| {
            if c.conn_id == conn_id {
                c.promoted = true;
                true
            } else {
                c.close("replaced by a newer connection");
                false
            }
        });
    }

    /// Whether `conn_id` is still the collector's live connection.
    pub fn is_current(&self, id: &CollectorId, conn_id: u64) -> bool {
        self.lock()
            .get(id)
            .is_some_and(|l| l.iter().any(|c| c.conn_id == conn_id && c.promoted))
    }

    /// How many more container updates `host` may have at `now`.
    pub fn update_budget(&self, host: &HostId, now: Instant) -> usize {
        let mut map = self.updates.lock().unwrap_or_else(|e| e.into_inner());
        let Some(seen) = map.get_mut(host) else {
            return MAX_UPDATES_PER_HOST;
        };
        while seen.front().is_some_and(|&t| now - t >= UPDATE_WINDOW) {
            seen.pop_front();
        }
        MAX_UPDATES_PER_HOST.saturating_sub(seen.len())
    }

    /// Counts `n` accepted updates of `host`.
    pub fn spend_updates(&self, host: &HostId, n: usize, now: Instant) {
        if n > 0 {
            let mut map = self.updates.lock().unwrap_or_else(|e| e.into_inner());
            let seen = map.entry(host.clone()).or_default();
            seen.extend(std::iter::repeat_n(now, n));
        }
    }

    /// Removes `conn_id` (no-op if it was already kicked or replaced).
    pub fn disconnect(&self, id: &CollectorId, conn_id: u64) {
        let mut map = self.lock();
        if let Some(list) = map.get_mut(id) {
            list.retain(|c| c.conn_id != conn_id);
            if list.is_empty() {
                map.remove(id);
            }
        }
    }

    /// Sends `cfg` to every open connection.
    pub fn push_config(&self, cfg: &CollectorConfig) {
        for c in self.lock().values().flatten() {
            let _ = c.tx.send(Control::Config(cfg.clone()));
        }
    }

    /// Closes every connection of collector `id`.
    pub fn kick(&self, id: &CollectorId) {
        if let Some(list) = self.lock().remove(id) {
            for c in list {
                c.close("collector revoked");
            }
        }
    }

    /// Closes every connection (e.g. after a TLS settings change).
    pub fn kick_all(&self) {
        for c in self.lock().drain().flat_map(|(_, l)| l) {
            c.close("hub settings changed; reconnect");
        }
    }

    /// True if the collector has a live (promoted) connection.
    pub fn online(&self, id: &CollectorId) -> bool {
        self.lock()
            .get(id)
            .is_some_and(|l| l.iter().any(|c| c.promoted))
    }

    /// The live connection's info, if any.
    pub fn info(&self, id: &CollectorId) -> Option<ConnInfo> {
        self.lock()
            .get(id)?
            .iter()
            .find(|c| c.promoted)
            .map(|c| c.info.clone())
    }

    /// Adds to the dropped-lines counter of `conn_id`.
    pub fn add_dropped(&self, id: &CollectorId, conn_id: u64, count: u64) {
        if let Some(c) = self
            .lock()
            .get_mut(id)
            .and_then(|l| l.iter_mut().find(|c| c.conn_id == conn_id))
        {
            c.info.dropped = c.info.dropped.saturating_add(count);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_promoted_connection_is_current() {
        let reg = Registry::new();
        let id = CollectorId("c".into());
        let old = reg.connect(&id, "v", "x", 1).conn_id;
        reg.promote(&id, old);
        let new = reg.connect(&id, "v", "x", 2).conn_id;
        assert!(reg.is_current(&id, old) && !reg.is_current(&id, new));
        reg.promote(&id, new);
        assert!(!reg.is_current(&id, old) && reg.is_current(&id, new));
    }

    #[test]
    fn the_update_budget_refills_after_the_window() {
        let reg = Registry::new();
        let host = HostId("h".into());
        let t = Instant::now();
        assert_eq!(reg.update_budget(&host, t), MAX_UPDATES_PER_HOST);
        reg.spend_updates(&host, MAX_UPDATES_PER_HOST, t);
        assert_eq!(reg.update_budget(&host, t), 0);
        assert_eq!(
            reg.update_budget(&host, t + UPDATE_WINDOW),
            MAX_UPDATES_PER_HOST
        );
    }

    fn id(s: &str) -> CollectorId {
        CollectorId(s.to_string())
    }

    fn closed(r: &mut Registration) -> bool {
        matches!(r.rx.try_recv(), Ok(Control::Close(_)))
    }

    #[test]
    fn pending_until_promoted_then_replaces_others() {
        let reg = Registry::new();
        let mut a = reg.connect(&id("c1"), "0.1.0", "TLS13_AES_256_GCM_SHA384", 1);
        assert!(!reg.online(&id("c1")));
        reg.promote(&id("c1"), a.conn_id);
        assert!(reg.online(&id("c1")));
        assert_eq!(reg.info(&id("c1")).unwrap().connected_ms, 1);

        // A probe connects and leaves: `a` is untouched.
        let mut probe = reg.connect(&id("c1"), "0.1.0", "x", 2);
        reg.disconnect(&id("c1"), probe.conn_id);
        assert!(!closed(&mut a));
        assert!(!closed(&mut probe));
        assert!(reg.online(&id("c1")));

        // A real second connection promotes and closes `a`.
        let mut b = reg.connect(&id("c1"), "0.2.0", "x", 3);
        reg.promote(&id("c1"), b.conn_id);
        assert!(closed(&mut a));
        assert!(!closed(&mut b));
        assert_eq!(reg.info(&id("c1")).unwrap().version, "0.2.0");
        // `a` disconnecting late does not remove `b`.
        reg.disconnect(&id("c1"), a.conn_id);
        assert!(reg.online(&id("c1")));
    }

    #[test]
    fn cap_never_evicts_the_promoted_connection() {
        let reg = Registry::new();
        let mut live = reg.connect(&id("c1"), "v", "c", 1);
        reg.promote(&id("c1"), live.conn_id);
        let mut pending: Vec<_> = (0..MAX_PER_COLLECTOR)
            .map(|_| reg.connect(&id("c1"), "v", "c", 2))
            .collect();
        assert!(!closed(&mut live), "promoted connection evicted");
        assert!(reg.online(&id("c1")));
        assert_eq!(reg.info(&id("c1")).unwrap().connected_ms, 1);
        assert!(closed(&mut pending[0]), "oldest pending evicted");
        for p in &mut pending[1..] {
            assert!(!closed(p));
        }
    }

    #[test]
    fn kick_dropped_config_and_cap() {
        let reg = Registry::new();
        let mut a = reg.connect(&id("c1"), "v", "c", 1);
        let mut other = reg.connect(&id("c2"), "v", "c", 1);
        reg.promote(&id("c1"), a.conn_id);
        reg.add_dropped(&id("c1"), a.conn_id, 5);
        reg.add_dropped(&id("c1"), a.conn_id, u64::MAX);
        assert_eq!(reg.info(&id("c1")).unwrap().dropped, u64::MAX);

        reg.push_config(&CollectorConfig::default());
        assert!(matches!(a.rx.try_recv(), Ok(Control::Config(_))));
        assert!(matches!(other.rx.try_recv(), Ok(Control::Config(_))));

        reg.kick(&id("c1"));
        assert!(closed(&mut a));
        assert!(!reg.online(&id("c1")));
        // Promoting a kicked connection does nothing.
        reg.promote(&id("c1"), a.conn_id);
        assert!(!reg.online(&id("c1")));

        let mut regs: Vec<_> = (0..MAX_PER_COLLECTOR + 1)
            .map(|_| reg.connect(&id("c3"), "v", "c", 1))
            .collect();
        assert!(closed(&mut regs[0]), "oldest pending closed beyond the cap");
        assert!(!closed(&mut regs[1]));

        reg.kick_all();
        assert!(closed(&mut other));
        assert!(closed(&mut regs[1]));
    }
}
