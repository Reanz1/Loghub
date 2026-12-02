//! Listen mode: the hub dials collectors.
//!
//! One task per collector with a `dial_addr`: TCP connect, TLS as the client
//! (the hub certificate is the client certificate), then the hub serves only
//! `/ingest/v1` ([`dialed_router`]) on that stream while the collector sends
//! the WebSocket upgrade with its token. Each task publishes a
//! [`LinkStatus`]. A supervisor keeps the tasks in step with the database.
//!
//! The dialer never sees tokens; never log line text here.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use loghub_tls::{Fingerprint, MISMATCH_TEXT, PeerPin, Strength, presented_fingerprint};
use rand::RngExt;
use rustls::pki_types::ServerName;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;

use crate::api::settings::stored_strength;
use crate::crypto::tls::ServerTls;
use crate::ingest::{DialPhase, Dialed, dialed_router};
use crate::now_ms;
use crate::state::AppState;
use crate::store::{self, CollectorId, CollectorRow, StoreError};

/// Default collector listen port.
pub const DEFAULT_PORT: u16 = 8444;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TLS_TIMEOUT: Duration = Duration::from_secs(10);
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// Time for the request to be answered once its headers are in. Counted
/// together with [`HEADER_TIMEOUT`]; it never limits a session.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// The supervisor re-reads the collectors this often (and on every poke).
const TICK: Duration = Duration::from_secs(30);
const RETRY_MAX_SECS: u64 = 30;
/// A session at least this long resets the retry delay.
const LONG_SESSION: Duration = Duration::from_secs(30);
/// Sent as the TLS server name; the collector certificate is checked by
/// fingerprint only.
const SERVER_NAME: &str = "loghub-collector";

const WAITING_DETAIL: &str =
    "closed before any request; check the hub fingerprint and allow_from in the collector's config";
const CERT_CHANGED_DETAIL: &str = "the collector at this address has a different certificate: \
     if you reinstalled it or moved it to another host, use Forget certificate; \
     otherwise check the address";
const CLOSED_DURING_TLS_DETAIL: &str = "the collector closed the connection during TLS: \
     check that its allow_from lists this hub's address (as the collector sees it) \
     and that its fingerprint is this hub's";
const TIMED_OUT: &str = "timed out";

/// "host[:port]" -> "host:port". Host: IPv4, IPv6 (bare or bracketed; stored
/// bracketed) or a DNS name (ASCII letters, digits, '-', '.'; lowercased).
/// None for anything else or port 0.
pub fn normalize_addr(raw: &str) -> Option<String> {
    if let Ok(sa) = raw.parse::<SocketAddr>() {
        let scoped = matches!(sa, SocketAddr::V6(v6) if v6.scope_id() != 0);
        return (sa.port() != 0 && !scoped).then(|| join(sa.ip(), sa.port()));
    }
    if let Ok(ip) = raw.parse::<IpAddr>() {
        return Some(join(ip, DEFAULT_PORT));
    }
    if let Some(inner) = raw.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        let ip = inner.parse::<Ipv6Addr>().ok()?;
        return Some(join(IpAddr::V6(ip), DEFAULT_PORT));
    }
    let (host, port) = match raw.rsplit_once(':') {
        Some((host, port)) => (host, port.parse::<u16>().ok().filter(|&p| p != 0)?),
        None => (raw, DEFAULT_PORT),
    };
    let valid = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'.');
    valid.then(|| format!("{}:{port}", host.to_ascii_lowercase()))
}

/// IPv4-mapped IPv6 (`::ffff:a.b.c.d`) is stored as plain IPv4.
fn join(ip: IpAddr, port: u16) -> String {
    match ip.to_canonical() {
        IpAddr::V4(ip) => format!("{ip}:{port}"),
        IpAddr::V6(ip) => format!("[{ip}]:{port}"),
    }
}

/// The state of one listen-mode collector's link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Connecting,
    Connected,
    Unreachable,
    HandshakeFailed,
    CertChanged,
    Rejected,
}

/// A link state with a short detail text and the time (ms since the epoch)
/// it was entered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkStatus {
    pub state: LinkState,
    pub detail: String,
    pub since_ms: i64,
}

/// Link statuses of listen-mode collectors, and the wake-up for the
/// supervisor and waiting dial tasks.
pub struct Dialer {
    statuses: Mutex<HashMap<CollectorId, LinkStatus>>,
    pokes: watch::Sender<u64>,
}

impl Default for Dialer {
    fn default() -> Self {
        Self::new()
    }
}

impl Dialer {
    pub fn new() -> Dialer {
        Dialer {
            statuses: Mutex::default(),
            pokes: watch::channel(0).0,
        }
    }

    /// Re-reads the collectors now and cuts every retry wait short. Call
    /// after adding, changing or deleting a collector's address.
    pub fn poke(&self) {
        self.pokes.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// The link status of `id`; `None` when no dial task runs for it.
    pub fn status(&self, id: &CollectorId) -> Option<LinkStatus> {
        self.lock().get(id).cloned()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<CollectorId, LinkStatus>> {
        self.statuses.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A new dial task starts: `Connecting` from now.
    fn start(&self, id: &CollectorId, addr: &str) {
        tracing::info!(collector = %id.0, addr, "dialer: dialing collector");
        self.lock()
            .insert(id.clone(), status(LinkState::Connecting, String::new()));
    }

    /// Records `state`. `since_ms` only moves when the state changes.
    fn set(&self, id: &CollectorId, addr: &str, state: LinkState, detail: String) {
        let changed = {
            let mut map = self.lock();
            match map.get_mut(id) {
                Some(cur) if cur.state == state => {
                    cur.detail.clone_from(&detail);
                    false
                }
                _ => {
                    map.insert(id.clone(), status(state, detail.clone()));
                    true
                }
            }
        };
        match (changed, state) {
            (false, _) => {
                tracing::debug!(collector = %id.0, addr, ?state, %detail, "dialer: link state unchanged");
            }
            (true, LinkState::Connected) => {
                tracing::info!(collector = %id.0, addr, "dialer: collector connected");
            }
            // A session ended normally; the next attempt follows.
            (true, LinkState::Connecting) => {
                tracing::info!(collector = %id.0, addr, %detail, "dialer: link state changed");
            }
            (true, _) => {
                tracing::warn!(collector = %id.0, addr, ?state, %detail, "dialer: link state changed");
            }
        }
    }

    fn remove(&self, id: &CollectorId) {
        self.lock().remove(id);
    }
}

fn status(state: LinkState, detail: String) -> LinkStatus {
    LinkStatus {
        state,
        detail,
        since_ms: now_ms(),
    }
}

/// Supervisor: one dial task per collector with a `dial_addr`. Returns at
/// once when `state.server_tls` is None.
pub fn spawn(state: AppState) -> JoinHandle<()> {
    tokio::spawn(async move {
        let Some(tls) = state.server_tls.clone() else {
            return;
        };
        supervise(state, tls).await;
    })
}

/// A running dial task; aborted when dropped.
struct DialTask {
    addr: String,
    handle: JoinHandle<()>,
}

impl Drop for DialTask {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl DialTask {
    /// Aborts the task and waits until it is gone, so it cannot publish a
    /// status afterwards.
    async fn stop(mut self) {
        self.handle.abort();
        let _ = (&mut self.handle).await;
    }
}

async fn supervise(state: AppState, tls: Arc<ServerTls>) {
    let mut pokes = state.dialer.pokes.subscribe();
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut tasks: HashMap<CollectorId, DialTask> = HashMap::new();
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            Ok(()) = pokes.changed() => {}
        }
        match store::blocking(state.store.clone(), |s| s.list_collectors()).await {
            Ok(rows) => reconcile(&state, &tls, &mut tasks, rows).await,
            Err(e) => tracing::error!(error = %e, "dialer: cannot list collectors"),
        }
    }
}

/// Starts a task for each new address, restarts tasks whose address changed
/// (or that died), and stops those of collectors that are gone or back in
/// dial mode.
async fn reconcile(
    state: &AppState,
    tls: &Arc<ServerTls>,
    tasks: &mut HashMap<CollectorId, DialTask>,
    rows: Vec<CollectorRow>,
) {
    let wanted: HashMap<CollectorId, String> = rows
        .into_iter()
        .filter_map(|r| Some((r.id, r.dial_addr?)))
        .collect();
    let stale: Vec<CollectorId> = tasks
        .iter()
        .filter(|(id, t)| wanted.get(*id) != Some(&t.addr) || t.handle.is_finished())
        .map(|(id, _)| id.clone())
        .collect();
    for id in stale {
        if let Some(t) = tasks.remove(&id) {
            let live = !t.handle.is_finished();
            t.stop().await;
            // The session runs in its own task: end it too, so it cannot
            // outlive its address (or its collector).
            if live {
                state.registry.kick(&id);
            }
        }
        if !wanted.contains_key(&id) {
            state.dialer.remove(&id);
        }
    }
    for (id, addr) in wanted {
        if tasks.contains_key(&id) {
            continue;
        }
        let handle = tokio::spawn(dial_loop(
            state.clone(),
            tls.clone(),
            id.clone(),
            addr.clone(),
        ));
        tasks.insert(id, DialTask { addr, handle });
    }
}

/// Retry delay: 1 s doubling to 30 s, ±20 % jitter.
#[derive(Default)]
struct Retry {
    attempt: u32,
}

impl Retry {
    fn next_delay(&mut self) -> Duration {
        let base = (1u64 << self.attempt.min(5)).min(RETRY_MAX_SECS) as f64;
        self.attempt = self.attempt.saturating_add(1);
        Duration::from_secs_f64(base * rand::rng().random_range(0.8..=1.2))
    }
}

/// Dials `addr` for `id` until the collector is gone or has another address.
async fn dial_loop(state: AppState, tls: Arc<ServerTls>, id: CollectorId, addr: String) {
    let dialer = state.dialer.clone();
    dialer.start(&id, &addr);
    let mut pokes = dialer.pokes.subscribe();
    let mut retry = Retry::default();
    loop {
        let wanted = id.clone();
        let read = store::blocking(state.store.clone(), move |s| {
            let row = s.list_collectors()?.into_iter().find(|r| r.id == wanted);
            Ok::<_, StoreError>((row, stored_strength(s)?))
        })
        .await;
        match read {
            Ok((Some(row), strength)) if row.dial_addr.as_deref() == Some(addr.as_str()) => {
                match attempt(&state, &tls, &row, strength, &addr).await {
                    Ok(lasted) => {
                        if lasted >= LONG_SESSION {
                            retry = Retry::default();
                        }
                        dialer.set(&id, &addr, LinkState::Connecting, "session ended".into());
                    }
                    Err((state, detail)) => dialer.set(&id, &addr, state, detail),
                }
            }
            // Gone or moved: the supervisor stops or restarts this task.
            Ok(_) => return,
            Err(e) => {
                tracing::error!(collector = %id.0, error = %e, "dialer: cannot read collector")
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(retry.next_delay()) => {}
            Ok(()) = pokes.changed() => {}
        }
    }
}

/// One connection: TCP, TLS, then `/ingest/v1` served until the session
/// ends. Returns how long the session lasted, or the state and detail to
/// report when no session started.
async fn attempt(
    state: &AppState,
    tls: &ServerTls,
    row: &CollectorRow,
    strength: Strength,
    addr: &str,
) -> Result<Duration, (LinkState, String)> {
    let pin = row
        .peer_fingerprint
        .map_or(PeerPin::FirstUse, PeerPin::Pinned);
    let config = tls
        .dial_config(strength, pin)
        .map_err(|e| (LinkState::HandshakeFailed, format!("TLS config: {e}")))?;
    let tcp = match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
        Ok(Ok(tcp)) => tcp,
        Ok(Err(e)) => return Err((LinkState::Unreachable, e.to_string())),
        Err(_) => return Err((LinkState::Unreachable, TIMED_OUT.into())),
    };
    let name = ServerName::try_from(SERVER_NAME).expect("valid DNS name");
    let connect = TlsConnector::from(config).connect(name, tcp);
    let stream = match tokio::time::timeout(TLS_TIMEOUT, connect).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) if e.to_string().contains(MISMATCH_TEXT) => {
            return Err(cert_mismatch(state, row, presented_fingerprint(&e)).await);
        }
        Ok(Err(e)) => return Err((LinkState::HandshakeFailed, tls_failure(&e))),
        Err(_) => return Err((LinkState::HandshakeFailed, TIMED_OUT.into())),
    };
    let Some(peer) = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|c| c.first())
        .map(|c| Fingerprint::of_der(c))
    else {
        return Err((
            LinkState::HandshakeFailed,
            "no collector certificate".into(),
        ));
    };
    let (phase_tx, mut phase) = watch::channel(DialPhase::Waiting);
    let dialed = Dialed {
        collector: row.id.clone(),
        addr: addr.to_string(),
        peer,
        phase: Arc::new(phase_tx),
    };
    let service = TowerToHyperService::new(dialed_router(state.clone(), dialed));
    // Completes at the upgrade (or after one refused request: the dialed
    // router closes every other answer), not when the session ends; the
    // handler reports the rest through `phase`.
    let serve = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades();
    tokio::pin!(serve);
    // Bounds only the wait for an answer, so a stalled peer cannot hold this
    // task; once the phase leaves `Waiting` the deadline is off.
    let deadline = tokio::time::sleep(HEADER_TIMEOUT + ANSWER_TIMEOUT);
    tokio::pin!(deadline);
    let mut waiting = true;
    let served = loop {
        // Biased: a phase change that lands with the deadline wins.
        tokio::select! {
            biased;
            r = &mut serve => break r,
            r = phase.changed(), if waiting => {
                waiting = r.is_ok() && *phase.borrow_and_update() == DialPhase::Waiting;
            }
            _ = &mut deadline, if waiting => {
                if *phase.borrow() == DialPhase::Waiting {
                    return Err((LinkState::HandshakeFailed, TIMED_OUT.into()));
                }
                waiting = false;
            }
        }
    };
    let reached = *phase.borrow_and_update();
    if let Some(refused) = refusal(reached) {
        if let (DialPhase::Waiting, Err(e)) = (reached, served) {
            tracing::debug!(collector = %row.id.0, addr, error = %e, "dialer: no request");
        }
        return Err(refused);
    }
    state
        .dialer
        .set(&row.id, addr, LinkState::Connected, String::new());
    let started = Instant::now();
    // A closed channel (the upgrade failed after the answer) is an ended
    // session too.
    let _ = phase.wait_for(|p| *p == DialPhase::Done).await;
    Ok(started.elapsed())
}

/// The detail for a TLS handshake that failed for another reason than the
/// pin: a peer that closed the connection most likely refused this hub.
fn tls_failure(e: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe => {
            CLOSED_DURING_TLS_DETAIL.into()
        }
        _ => e.to_string(),
    }
}

/// The state and detail for a collector certificate that is not the pinned
/// one: `Rejected` when another collector pinned it (the address points at
/// that collector), else `CertChanged`.
async fn cert_mismatch(
    state: &AppState,
    row: &CollectorRow,
    presented: Option<Fingerprint>,
) -> (LinkState, String) {
    let changed = (LinkState::CertChanged, CERT_CHANGED_DETAIL.to_string());
    let Some(fp) = presented else {
        return changed;
    };
    let me = row.id.clone();
    let found = store::blocking(state.store.clone(), move |s| {
        let Some(other) = s
            .list_collectors()?
            .into_iter()
            .find(|r| r.id != me && r.peer_fingerprint == Some(fp))
        else {
            return Ok(None);
        };
        let name = s
            .list_hosts()?
            .into_iter()
            .find(|h| h.id == other.host_id)
            .map_or(other.id.0, |h| h.name);
        Ok::<_, StoreError>(Some(name))
    })
    .await;
    match found {
        Ok(Some(name)) => (
            LinkState::Rejected,
            format!("this address answers as collector {name}"),
        ),
        Ok(None) => changed,
        Err(e) => {
            tracing::error!(collector = %row.id.0, error = %e, "dialer: cannot read collectors");
            changed
        }
    }
}

/// The state and detail to report when a dialed connection ended in `phase`
/// without a session; `None` once a session started.
fn refusal(phase: DialPhase) -> Option<(LinkState, String)> {
    match phase {
        DialPhase::Waiting => Some((LinkState::HandshakeFailed, WAITING_DETAIL.into())),
        DialPhase::Rejected(reason) => Some((LinkState::Rejected, reason.into())),
        DialPhase::CertChanged => Some((LinkState::CertChanged, CERT_CHANGED_DETAIL.into())),
        DialPhase::Session | DialPhase::Done => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_maps_each_phase() {
        assert_eq!(
            refusal(DialPhase::Waiting),
            Some((LinkState::HandshakeFailed, WAITING_DETAIL.to_string()))
        );
        assert_eq!(
            refusal(DialPhase::Rejected("unknown token")),
            Some((LinkState::Rejected, "unknown token".to_string()))
        );
        assert_eq!(
            refusal(DialPhase::CertChanged),
            Some((LinkState::CertChanged, CERT_CHANGED_DETAIL.to_string()))
        );
        assert_eq!(refusal(DialPhase::Session), None);
        assert_eq!(refusal(DialPhase::Done), None);
    }

    #[test]
    fn closed_during_tls_names_allow_from() {
        use std::io::{Error, ErrorKind};
        for kind in [
            ErrorKind::UnexpectedEof,
            ErrorKind::ConnectionReset,
            ErrorKind::ConnectionAborted,
            ErrorKind::BrokenPipe,
        ] {
            assert_eq!(
                tls_failure(&Error::new(kind, "x")),
                CLOSED_DURING_TLS_DETAIL,
                "{kind:?}"
            );
        }
        let other = Error::new(
            ErrorKind::InvalidData,
            "received fatal alert: HandshakeFailure",
        );
        assert_eq!(tls_failure(&other), other.to_string());
    }

    #[test]
    fn normalize_addr_rules() {
        let ok = [
            ("192.0.2.50", "192.0.2.50:8444"),
            ("192.0.2.50:9000", "192.0.2.50:9000"),
            ("Collector.Lan", "collector.lan:8444"),
            ("collector.lan:9000", "collector.lan:9000"),
            ("2001:db8::5", "[2001:db8::5]:8444"),
            ("[2001:db8::5]", "[2001:db8::5]:8444"),
            ("[2001:db8::5]:9000", "[2001:db8::5]:9000"),
            ("::ffff:192.0.2.50", "192.0.2.50:8444"),
            ("[::ffff:192.0.2.50]", "192.0.2.50:8444"),
            ("[::ffff:192.0.2.50]:9000", "192.0.2.50:9000"),
        ];
        for (raw, want) in ok {
            assert_eq!(normalize_addr(raw).as_deref(), Some(want), "{raw}");
        }
        let long = "a".repeat(300);
        let bad = [
            "",
            "a b",
            "host:0",
            "host:70000",
            "host:abc",
            "host:",
            "http://x",
            "x/y",
            "a;b",
            "$(id)",
            "192.0.2.50:0",
            "[2001:db8::5]:0",
            "[collector.lan]:9000",
            long.as_str(),
        ];
        for raw in bad {
            assert_eq!(normalize_addr(raw), None, "{raw:?}");
        }
    }
}
