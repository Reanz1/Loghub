//! Collector ingest: `GET /ingest/v1` WebSocket.
//!
//! The bearer token is checked before the upgrade (`401` otherwise). The
//! collector must send `Hello` within 10 s; the hub answers `Welcome` then
//! `Config`. Every log line is masked again here (built-in plus stored custom
//! rules, one `BlockState` per connection and source) and clamped before it
//! is stored, whatever the collector did. Stored data is then published on
//! [`AppState::live`] without ever blocking on slow subscribers.
//!
//! The same handler serves connections the hub dialed itself (listen mode,
//! [`dialed_router`]): there the token must belong to the dialed collector,
//! and its certificate is pinned on first use. Collectors in listen mode are
//! refused on the normal inbound route (`403 listen_mode`).
//!
//! Never log tokens or line text here.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router, middleware};
use loghub_mask::{BlockState, Masker, clamp_len};
use loghub_proto::{
    CollectorConfig, CollectorMsg, ContainerMetrics, HostMetrics, HubMsg, ImageInfo, LogLine,
    MaskRuleSpec, PROTOCOL_VERSION, SourceInfo,
};
use loghub_tls::Fingerprint;
use tokio::sync::watch;

use crate::auth::error;
use crate::crypto::tokens;
use crate::now_ms;
use crate::state::AppState;
use crate::store::{
    self, CollectorId, CollectorRow, Detect, HostId, ImageUpdate, Origin, SourceId, Store,
    StoreError, StoredLine,
};
use crate::text::clean;

pub mod registry;

pub use registry::{ConnInfo, Registry};

/// Largest accepted WebSocket message (and frame).
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
/// Most lines accepted in one `Logs` message.
pub const MAX_BATCH_LINES: usize = 5000;
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const TOUCH_EVERY: Duration = Duration::from_secs(30);
const PING_EVERY: Duration = Duration::from_secs(30);
/// Closed when nothing (not even a pong) arrives for this long.
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// Bounds the `Hello` strings kept in the store.
const MAX_HELLO_FIELD: usize = 128;
/// Bounds the source and image strings kept in the store, in characters.
const MAX_SOURCE_NAME: usize = 256;
const MAX_IMAGE_REF: usize = 512;
const MAX_IMAGE_FIELD: usize = 128;
/// Sources kept per host; a `Sources` message beyond this is truncated.
pub const MAX_SOURCES_PER_HOST: usize = 1000;
/// Minimum gap between source-map refreshes caused by unknown keys.
const REFRESH_EVERY: Duration = Duration::from_secs(1);
/// Setting holding the custom mask rules (`[MaskRuleSpec]`).
pub const MASK_RULES_SETTING: &str = "mask_rules";

/// Events published on [`AppState::live`] for browser sockets and pollers.
///
/// Payloads are `Arc<[..]>` so every subscriber shares one copy; cloning an
/// event is cheap. Line text is already masked and clamped.
#[derive(Clone, Debug)]
pub enum LiveEvent {
    /// Newly stored lines of one source, oldest first.
    Lines {
        source: SourceId,
        lines: Arc<[StoredLine]>,
    },
    Metrics {
        host: HostId,
        origin: Origin,
        host_metrics: HostMetrics,
        sources: Arc<[(SourceId, ContainerMetrics)]>,
    },
    /// Hosts or sources were added, removed or changed.
    InventoryChanged,
    /// Containers of one host now run other images. For the notifier, which
    /// reads what is pending from the store.
    ContainerUpdated {
        host: HostId,
        updates: Arc<Vec<ImageUpdate>>,
        /// Changes over the host's limit, not in `updates`.
        overflow: usize,
    },
}

/// `/ingest/v1`, authenticated by the collector's bearer token (not by a
/// browser session).
pub fn router() -> Router<AppState> {
    Router::new().route("/ingest/v1", get(ingest))
}

/// Rejection reason of a dialed connection when the hub's store failed.
const INTERNAL_ERROR: &str = "internal error";

/// How far a dialed connection got, as seen by the dialer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialPhase {
    /// No request answered yet.
    Waiting,
    /// The request was refused for this reason.
    Rejected(&'static str),
    /// The right token, but the presented certificate is not the pinned one.
    CertChanged,
    /// Upgraded; the session runs.
    Session,
    /// The session ended.
    Done,
}

/// The collector a dialed connection belongs to, the certificate it
/// presented, and where the handler reports the [`DialPhase`].
#[derive(Clone)]
pub struct Dialed {
    pub collector: CollectorId,
    /// The address dialed; the collector's `dial_addr` must still be this.
    pub addr: String,
    pub peer: Fingerprint,
    pub phase: Arc<watch::Sender<DialPhase>>,
}

/// Only `GET /ingest/v1`, for one connection the hub dialed. Every answer
/// but the upgrade closes the connection.
pub fn dialed_router(st: AppState, dialed: Dialed) -> Router {
    Router::new()
        .route("/ingest/v1", get(ingest))
        .layer(middleware::map_response(close_unless_upgraded))
        .layer(Extension(dialed))
        .with_state(st)
}

/// `Connection: close` on any answer but `101`, so a dialed connection
/// serves one request. (hyper's `keep_alive(false)` would also add `close`
/// to the `101`, which WebSocket clients refuse.)
async fn close_unless_upgraded(mut res: Response) -> Response {
    if res.status() != StatusCode::SWITCHING_PROTOCOLS {
        res.headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    res
}

/// The config sent to collectors on connect: defaults plus the custom mask
/// rules stored in setting [`MASK_RULES_SETTING`].
pub fn current_config(store: &dyn Store) -> store::Result<CollectorConfig> {
    let mut cfg = CollectorConfig::default();
    if let Some(v) = store.get_setting(MASK_RULES_SETTING)? {
        match serde_json::from_value::<Vec<MaskRuleSpec>>(v) {
            Ok(rules) => cfg.custom_mask_rules = rules,
            Err(e) => tracing::warn!(error = %e, "ingest: ignoring malformed mask_rules setting"),
        }
    }
    Ok(cfg)
}

/// Built-in rules plus `rules`; built-in only if `rules` do not compile.
fn masker_for(rules: &[MaskRuleSpec]) -> Masker {
    Masker::with_custom(rules).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "ingest: custom mask rules rejected; using built-in rules");
        Masker::builtin()
    })
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = v.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() && token.len() <= 256)
        .then_some(token)
}

/// Reports `phase` to the dialer, on a dialed connection only.
fn report(dialed: Option<&Dialed>, phase: DialPhase) {
    if let Some(d) = dialed {
        d.phase.send_replace(phase);
    }
}

/// [`report`]s `phase` and answers `status` with `code`.
fn refuse(
    dialed: Option<&Dialed>,
    phase: DialPhase,
    status: StatusCode,
    code: &'static str,
) -> Response {
    report(dialed, phase);
    error(status, code)
}

async fn ingest(
    State(st): State<AppState>,
    dialed: Option<Extension<Dialed>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let dialed = dialed.map(|Extension(d)| d);
    let Some(token) = bearer(&headers) else {
        return refuse(
            dialed.as_ref(),
            DialPhase::Rejected("no token sent"),
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        );
    };
    let hash = tokens::hash(token);
    let row = match store::blocking(st.store.clone(), move |s| s.collector_by_token(&hash)).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return refuse(
                dialed.as_ref(),
                DialPhase::Rejected("unknown token"),
                StatusCode::UNAUTHORIZED,
                "unauthorized",
            );
        }
        Err(e) => {
            tracing::error!(error = %e, "ingest: token lookup failed");
            return refuse(
                dialed.as_ref(),
                DialPhase::Rejected(INTERNAL_ERROR),
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
            );
        }
    };
    match &dialed {
        None if row.dial_addr.is_some() => {
            tracing::info!(
                collector = %row.id.0,
                "ingest: inbound connection refused: the collector is in listen mode (403 listen_mode)"
            );
            return error(StatusCode::FORBIDDEN, "listen_mode");
        }
        None => {}
        Some(d) => {
            if let Some(res) = refuse_dialed(&st, &row, d).await {
                return res;
            }
        }
    }
    let ws = match ws {
        Ok(ws) => ws,
        Err(rejection) => {
            report(
                dialed.as_ref(),
                DialPhase::Rejected("not a WebSocket upgrade"),
            );
            return rejection.into_response();
        }
    };
    report(dialed.as_ref(), DialPhase::Session);
    ws.max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| async move {
            let id = row.id.clone();
            Connection::run(st, row, socket).await;
            tracing::info!(collector = %id.0, "ingest: collector disconnected");
            report(dialed.as_ref(), DialPhase::Done);
        })
}

/// On a dialed connection: the token must belong to the dialed collector,
/// whose address must still be the one dialed, and the presented certificate
/// must be the pinned one (pinned now if none is stored). `Some` is the
/// refusal to answer.
async fn refuse_dialed(st: &AppState, row: &CollectorRow, d: &Dialed) -> Option<Response> {
    if row.id != d.collector {
        return Some(refuse(
            Some(d),
            DialPhase::Rejected("token belongs to another collector"),
            StatusCode::FORBIDDEN,
            "wrong_collector",
        ));
    }
    if row.dial_addr.as_deref() != Some(d.addr.as_str()) {
        return Some(refuse(
            Some(d),
            DialPhase::Rejected("address changed"),
            StatusCode::FORBIDDEN,
            "address_changed",
        ));
    }
    let (id, peer) = (row.id.clone(), d.peer);
    match store::blocking(st.store.clone(), move |s| s.pin_collector_peer(&id, &peer)).await {
        Ok(true) => None,
        Ok(false) => Some(refuse(
            Some(d),
            DialPhase::CertChanged,
            StatusCode::FORBIDDEN,
            "certificate_changed",
        )),
        Err(StoreError::NotFound) => Some(refuse(
            Some(d),
            DialPhase::Rejected("unknown token"),
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        )),
        Err(e) => {
            tracing::error!(error = %e, "ingest: pinning the collector certificate failed");
            Some(refuse(
                Some(d),
                DialPhase::Rejected(INTERNAL_ERROR),
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
            ))
        }
    }
}

fn truncate(s: &str, max: usize) -> String {
    s[..s.floor_char_boundary(max)].to_string()
}

/// Why a connection ends. `Fail` sends `HubMsg::Error` first.
enum End {
    /// Peer closed, transport failed, or a close frame was already sent.
    Gone,
    /// Close frame only (kick, replacement).
    Close(&'static str),
    Fail {
        code: &'static str,
        message: String,
        close: u16,
    },
}

fn fail(code: &'static str, message: impl Into<String>) -> End {
    End::Fail {
        code,
        message: message.into(),
        close: close_code::POLICY,
    }
}

/// A store failure ends the connection: a deleted collector or host is a
/// removal, anything else is an internal error.
fn store_end(e: StoreError, collector: &CollectorRow) -> End {
    match e {
        StoreError::NotFound => {
            tracing::warn!(
                collector = %collector.id.0,
                host = %collector.host_id.0,
                "ingest: host or collector removed, closing connection"
            );
            End::Close("host or collector removed")
        }
        e => internal(e),
    }
}

fn internal(e: StoreError) -> End {
    tracing::error!(error = %e, "ingest: store error");
    End::Fail {
        code: "internal",
        message: "hub storage error".into(),
        close: close_code::ERROR,
    }
}

async fn send_msg(ws: &mut WebSocket, msg: &HubMsg) -> Result<(), End> {
    let text = serde_json::to_string(msg).map_err(|_| End::Gone)?;
    send_raw(ws, Message::text(text)).await
}

async fn send_raw(ws: &mut WebSocket, msg: Message) -> Result<(), End> {
    match tokio::time::timeout(SEND_TIMEOUT, ws.send(msg)).await {
        Ok(Ok(())) => Ok(()),
        _ => Err(End::Gone),
    }
}

async fn close_with(ws: &mut WebSocket, code: u16, reason: &'static str) {
    let _ = send_raw(
        ws,
        Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })),
    )
    .await;
}

async fn finish(ws: &mut WebSocket, collector: &CollectorId, end: End) {
    match end {
        End::Gone => {}
        End::Close(reason) => close_with(ws, close_code::NORMAL, reason).await,
        End::Fail {
            code,
            message,
            close,
        } => {
            tracing::warn!(collector = %collector.0, code, "ingest: closing collector connection");
            let _ = send_msg(
                ws,
                &HubMsg::Error {
                    code: code.to_string(),
                    message,
                },
            )
            .await;
            close_with(ws, close, code).await;
        }
    }
}

/// The `Hello` fields kept for the connection.
struct Hello {
    version: String,
    cipher: String,
}

/// Waits for `Hello` and checks the protocol version.
async fn read_hello(ws: &mut WebSocket) -> Result<Hello, End> {
    let first = async {
        loop {
            match ws.recv().await {
                Some(Ok(Message::Text(t))) => return Ok(t),
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return Err(End::Gone),
                Some(Ok(_)) => {}
            }
        }
    };
    let text = tokio::time::timeout(HELLO_TIMEOUT, first)
        .await
        .map_err(|_| fail("hello_timeout", "no hello within 10 s"))??;
    match serde_json::from_str::<CollectorMsg>(&text) {
        Ok(CollectorMsg::Hello {
            protocol,
            collector_version,
            cipher,
            ..
        }) => {
            if protocol != PROTOCOL_VERSION {
                return Err(fail(
                    "protocol_unsupported",
                    format!("hub speaks protocol {PROTOCOL_VERSION}, collector sent {protocol}"),
                ));
            }
            Ok(Hello {
                version: truncate(&collector_version, MAX_HELLO_FIELD),
                cipher: truncate(&cipher, MAX_HELLO_FIELD),
            })
        }
        _ => Err(fail("bad_hello", "first message must be hello")),
    }
}

/// The last entry of each key, in the order of those entries.
fn last_per_key(sources: Vec<SourceInfo>) -> Vec<SourceInfo> {
    let mut seen = HashSet::new();
    let mut out: Vec<SourceInfo> = sources
        .into_iter()
        .rev()
        .filter(|s| seen.insert(s.key.clone()))
        .collect();
    out.reverse();
    out
}

/// Names and image strings come from the collector and end up in
/// notifications: bounded and free of control and format characters. An image
/// without an id is dropped.
fn clean_source(source: &mut SourceInfo) {
    source.name = clean(&source.name, MAX_SOURCE_NAME);
    if source.name.is_empty() {
        source.name = clean(&source.key, MAX_SOURCE_NAME);
    }
    source.image = source.image.take().and_then(|i| {
        let id = clean(&i.id, MAX_IMAGE_FIELD);
        let reference = clean(&i.reference, MAX_IMAGE_REF);
        (!id.is_empty()).then(|| ImageInfo {
            reference: if reference.is_empty() {
                id.clone()
            } else {
                reference
            },
            id,
            version: i
                .version
                .map(|v| clean(&v, MAX_IMAGE_FIELD))
                .filter(|v| !v.is_empty()),
        })
    });
}

/// `sources` without the images already stored from the `last` list, so the
/// store only compares those that changed.
fn changed_images(sources: &[SourceInfo], last: Option<&[SourceInfo]>) -> Vec<SourceInfo> {
    let last: HashMap<&str, &ImageInfo> = last
        .unwrap_or_default()
        .iter()
        .filter_map(|s| Some((s.key.as_str(), s.image.as_ref()?)))
        .collect();
    sources
        .iter()
        .map(|s| SourceInfo {
            image: s
                .image
                .clone()
                .filter(|i| last.get(s.key.as_str()) != Some(&i)),
            ..s.clone()
        })
        .collect()
}

/// Group per source, keeping order.
fn group_by_source(
    ids: Vec<i64>,
    rows: Vec<(SourceId, LogLine)>,
) -> Vec<(SourceId, Vec<StoredLine>)> {
    let mut groups: Vec<(SourceId, Vec<StoredLine>)> = Vec::new();
    let mut index: HashMap<SourceId, usize> = HashMap::new();
    for (id, (sid, l)) in ids.into_iter().zip(rows) {
        let i = *index.entry(sid).or_insert_with(|| {
            groups.push((sid, Vec::new()));
            groups.len() - 1
        });
        groups[i].1.push(StoredLine {
            id,
            source_id: sid,
            ts_ms: l.ts_ms,
            level: l.level,
            stream: l.stream,
            text: l.text,
        });
    }
    groups
}

/// One collector connection after the upgrade.
struct Connection {
    st: AppState,
    collector: CollectorRow,
    conn_id: u64,
    hello: Hello,
    masker: Masker,
    /// Source key -> id for this host.
    sources: HashMap<String, SourceId>,
    /// The last `Sources` list on this connection.
    last_sources: Option<Vec<SourceInfo>>,
    blocks: HashMap<SourceId, BlockState>,
    promoted: bool,
    last_touch: Instant,
    /// Last refresh of `sources` caused by an unknown key.
    last_refresh: Option<Instant>,
    /// The source-cap warning was logged on this connection.
    cap_warned: bool,
}

impl Connection {
    async fn run(st: AppState, collector: CollectorRow, mut ws: WebSocket) {
        let hello = match read_hello(&mut ws).await {
            Ok(h) => h,
            Err(end) => return finish(&mut ws, &collector.id, end).await,
        };
        // Register before the store check: a DELETE racing with this
        // handshake either kicks the registration or makes the touch fail.
        let mut reg = st
            .registry
            .connect(&collector.id, &hello.version, &hello.cipher, now_ms());
        let id = collector.id.clone();
        let mut conn = Connection {
            st: st.clone(),
            collector,
            conn_id: reg.conn_id,
            hello,
            masker: Masker::builtin(),
            sources: HashMap::new(),
            last_sources: None,
            blocks: HashMap::new(),
            promoted: false,
            last_touch: Instant::now(),
            last_refresh: None,
            cap_warned: false,
        };
        let end = match conn.start(&mut ws).await {
            Ok(()) => {
                let Err(end) = conn.serve(&mut ws, &mut reg.rx).await;
                end
            }
            Err(end) => end,
        };
        st.registry.disconnect(&id, reg.conn_id);
        if conn.promoted {
            // The collector went offline: boards must re-read the inventory.
            conn.st.publish(LiveEvent::InventoryChanged);
        }
        finish(&mut ws, &id, end).await;
    }

    /// Touch, Welcome, Config, initial source map.
    async fn start(&mut self, ws: &mut WebSocket) -> Result<(), End> {
        let host = self.collector.host_id.clone();
        let (id, version, cipher, now) = self.touch_args();
        let (cfg, sources) = store::blocking(self.st.store.clone(), move |s| {
            s.touch_collector(&id, &version, &cipher, now)?;
            Ok::<_, StoreError>((current_config(s)?, s.list_sources(&host)?))
        })
        .await
        .map_err(|e| store_end(e, &self.collector))?;
        self.sources = sources.into_iter().map(|r| (r.info.key, r.id)).collect();
        self.masker = masker_for(&cfg.custom_mask_rules);
        tracing::info!(
            collector = %self.collector.id.0,
            host = %self.collector.host_id.0,
            version = %self.hello.version,
            "ingest: collector connected"
        );
        send_msg(
            ws,
            &HubMsg::Welcome {
                host_id: self.collector.host_id.0.clone(),
            },
        )
        .await?;
        send_msg(ws, &HubMsg::Config { config: cfg }).await
    }

    async fn serve(
        &mut self,
        ws: &mut WebSocket,
        control: &mut tokio::sync::mpsc::UnboundedReceiver<registry::Control>,
    ) -> Result<Infallible, End> {
        let promote = tokio::time::sleep(registry::PROMOTE_AFTER);
        tokio::pin!(promote);
        let mut ping =
            tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
        let mut last_rx = Instant::now();
        loop {
            tokio::select! {
                incoming = ws.recv() => {
                    last_rx = Instant::now();
                    match incoming {
                        Some(Ok(Message::Text(t))) => self.handle_text(t.as_str()).await?,
                        Some(Ok(Message::Close(_))) | None => return Err(End::Gone),
                        Some(Ok(_)) => {} // binary ignored; pings answered by axum
                        Some(Err(e)) => return Err(self.read_error(e)),
                    }
                    self.maybe_touch().await?;
                }
                ctl = control.recv() => match ctl {
                    Some(registry::Control::Config(cfg)) => {
                        self.masker = masker_for(&cfg.custom_mask_rules);
                        send_msg(ws, &HubMsg::Config { config: cfg }).await?;
                    }
                    Some(registry::Control::Close(reason)) => return Err(End::Close(reason)),
                    // The registry is part of AppState; it outlives us.
                    None => return Err(End::Close("hub shutting down")),
                },
                _ = &mut promote, if !self.promoted => self.promote(),
                _ = ping.tick() => {
                    if last_rx.elapsed() >= IDLE_TIMEOUT {
                        return Err(fail("idle_timeout", "nothing received for 90 s"));
                    }
                    send_raw(ws, Message::Ping(Default::default())).await?;
                }
            }
        }
    }

    fn read_error(&self, e: axum::Error) -> End {
        // tungstenite reports an oversized message or frame as
        // `Error::Capacity`, displayed "Space limit exceeded: ...". axum does
        // not re-export the type, so match the text.
        if e.to_string().starts_with("Space limit exceeded") {
            return End::Fail {
                code: "message_too_large",
                message: format!("messages are limited to {MAX_MESSAGE_BYTES} bytes"),
                close: close_code::SIZE,
            };
        }
        tracing::debug!(collector = %self.collector.id.0, error = %e, "ingest: read error");
        End::Gone
    }

    fn promote(&mut self) {
        self.promoted = true;
        self.st.registry.promote(&self.collector.id, self.conn_id);
        // The collector is now online: boards must re-read the inventory.
        self.st.publish(LiveEvent::InventoryChanged);
    }

    /// What `touch_collector` needs: `(id, version, cipher, now)`.
    fn touch_args(&self) -> (CollectorId, String, String, i64) {
        (
            self.collector.id.clone(),
            self.hello.version.clone(),
            self.hello.cipher.clone(),
            now_ms(),
        )
    }

    async fn maybe_touch(&mut self) -> Result<(), End> {
        if self.last_touch.elapsed() < TOUCH_EVERY {
            return Ok(());
        }
        self.last_touch = Instant::now();
        let (id, version, cipher, now) = self.touch_args();
        store::blocking(self.st.store.clone(), move |s| {
            s.touch_collector(&id, &version, &cipher, now)
        })
        .await
        .map_err(|e| store_end(e, &self.collector))
    }

    async fn handle_text(&mut self, text: &str) -> Result<(), End> {
        let msg = serde_json::from_str::<CollectorMsg>(text)
            .map_err(|_| fail("bad_message", "unparsable collector message"))?;
        // A duplicate hello is ignored and does not count as data.
        if !matches!(msg, CollectorMsg::Hello { .. }) && !self.promoted {
            self.promote();
        }
        match msg {
            CollectorMsg::Hello { .. } => Ok(()),
            CollectorMsg::Sources { sources } => self.on_sources(sources).await,
            CollectorMsg::Logs { lines } => self.on_logs(lines).await,
            CollectorMsg::Metrics { host, containers } => self.on_metrics(host, containers).await,
            CollectorMsg::Dropped { count } => {
                tracing::warn!(
                    collector = %self.collector.id.0,
                    count,
                    "ingest: collector dropped lines (outbox full)"
                );
                self.st
                    .registry
                    .add_dropped(&self.collector.id, self.conn_id, count);
                Ok(())
            }
        }
    }

    async fn refresh_sources(&mut self) -> Result<(), End> {
        let host = self.collector.host_id.clone();
        let rows = store::blocking(self.st.store.clone(), move |s| s.list_sources(&host))
            .await
            .map_err(internal)?;
        self.sources = rows.into_iter().map(|r| (r.info.key, r.id)).collect();
        Ok(())
    }

    /// Refreshes the source map if any of `keys` is unknown, at most once
    /// per [`REFRESH_EVERY`].
    async fn resolve<'k>(
        &mut self,
        keys: impl Iterator<Item = &'k str> + Clone,
    ) -> Result<(), End> {
        let due = self
            .last_refresh
            .is_none_or(|t| t.elapsed() >= REFRESH_EVERY);
        if due && keys.clone().any(|k| !self.sources.contains_key(k)) {
            self.last_refresh = Some(Instant::now());
            self.refresh_sources().await?;
        }
        Ok(())
    }

    /// Keeps the last of each key, and known sources and new ones up to
    /// [`MAX_SOURCES_PER_HOST`].
    fn cap_sources(&mut self, sources: Vec<SourceInfo>) -> Vec<SourceInfo> {
        let mut room = MAX_SOURCES_PER_HOST.saturating_sub(self.sources.len());
        let mut new_keys = HashSet::new();
        let mut ignored = 0usize;
        let kept: Vec<SourceInfo> = last_per_key(sources)
            .into_iter()
            .filter(|s| {
                if self.sources.contains_key(&s.key) || new_keys.contains(&s.key) {
                    return true;
                }
                if room == 0 {
                    ignored += 1;
                    return false;
                }
                room -= 1;
                new_keys.insert(s.key.clone());
                true
            })
            .collect();
        if ignored > 0 && !self.cap_warned {
            self.cap_warned = true;
            tracing::warn!(
                collector = %self.collector.id.0,
                ignored,
                max = MAX_SOURCES_PER_HOST,
                "ingest: host source limit reached; ignoring new sources"
            );
        }
        kept
    }

    async fn on_sources(&mut self, sources: Vec<SourceInfo>) -> Result<(), End> {
        // A replaced connection may still deliver an old list, which would
        // undo the newer images.
        let registry = Arc::clone(&self.st.registry);
        let (id, conn_id) = (self.collector.id.clone(), self.conn_id);
        if !registry.is_current(&id, conn_id) {
            return Ok(());
        }
        let mut sources = self.cap_sources(sources);
        sources.iter_mut().for_each(clean_source);
        let host = self.collector.host_id.clone();
        let input = changed_images(&sources, self.last_sources.as_deref());
        let budget = registry.update_budget(&host, Instant::now());
        let upserted = store::blocking(self.st.store.clone(), move |s| {
            s.upsert_sources_detect(
                &host,
                &input,
                &Detect {
                    now_ms: now_ms(),
                    budget,
                    current: &|| registry.is_current(&id, conn_id),
                },
            )
        })
        .await
        .map_err(|e| store_end(e, &self.collector))?;
        // Replaced while waiting for the store: nothing was written.
        if upserted.ids.is_empty() && !sources.is_empty() {
            return Ok(());
        }
        let host = &self.collector.host_id;
        self.st
            .registry
            .spend_updates(host, upserted.spent, Instant::now());
        self.sources.extend(upserted.ids);
        // Any difference from the previous list (added, removed, renamed or
        // changed state); the first list on a connection always counts.
        if self.last_sources.as_ref() != Some(&sources) {
            self.st.publish(LiveEvent::InventoryChanged);
        }
        self.last_sources = Some(sources);
        if !upserted.updates.is_empty() || upserted.overflow > 0 {
            self.st.publish(LiveEvent::ContainerUpdated {
                host: self.collector.host_id.clone(),
                updates: Arc::new(upserted.updates),
                overflow: upserted.overflow,
            });
        }
        Ok(())
    }

    /// Masks each line in order; lines of unknown sources are dropped and
    /// counted.
    fn mask_lines(&mut self, lines: Vec<LogLine>) -> (Vec<(SourceId, LogLine)>, usize) {
        let mut rows: Vec<(SourceId, LogLine)> = Vec::with_capacity(lines.len());
        let mut unknown = 0usize;
        for mut l in lines {
            let Some(&sid) = self.sources.get(&l.source) else {
                unknown += 1;
                continue;
            };
            let block = self.blocks.entry(sid).or_default();
            let text = clamp_len(&self.masker.mask(block, &l.text)).into_owned();
            l.text = text;
            rows.push((sid, l));
        }
        (rows, unknown)
    }

    async fn on_logs(&mut self, lines: Vec<LogLine>) -> Result<(), End> {
        if lines.len() > MAX_BATCH_LINES {
            return Err(fail(
                "batch_too_large",
                format!("at most {MAX_BATCH_LINES} lines per message"),
            ));
        }
        self.resolve(lines.iter().map(|l| l.source.as_str()))
            .await?;
        let (rows, unknown) = self.mask_lines(lines);
        if unknown > 0 {
            tracing::warn!(
                collector = %self.collector.id.0,
                unknown,
                "ingest: skipped lines for unknown sources"
            );
        }
        if rows.is_empty() {
            return Ok(());
        }
        let (ids, rows) = store::blocking(self.st.store.clone(), move |s| {
            s.insert_lines(&rows).map(|ids| (ids, rows))
        })
        .await
        .map_err(|e| store_end(e, &self.collector))?;

        for (source, lines) in group_by_source(ids, rows) {
            self.st.publish(LiveEvent::Lines {
                source,
                lines: lines.into(),
            });
        }
        Ok(())
    }

    async fn on_metrics(
        &mut self,
        mut host_metrics: HostMetrics,
        containers: Vec<ContainerMetrics>,
    ) -> Result<(), End> {
        self.resolve(containers.iter().map(|c| c.source.as_str()))
            .await?;
        // Freshness is judged against hub time, so stamp samples with the
        // hub's receive time: a guest clock that is off cannot make a dead
        // collector look current, or a live one look stale.
        let received = now_ms();
        host_metrics.ts_ms = received;
        let sources: Arc<[(SourceId, ContainerMetrics)]> = containers
            .into_iter()
            .filter_map(|mut c| {
                c.ts_ms = received;
                self.sources.get(&c.source).map(|&sid| (sid, c))
            })
            .collect();
        let host = self.collector.host_id.clone();
        let (hm, srcs) = (host_metrics.clone(), Arc::clone(&sources));
        store::blocking(self.st.store.clone(), move |s| {
            s.record_metrics(&host, Origin::Collector, &hm, &srcs)
        })
        .await
        .map_err(|e| store_end(e, &self.collector))?;
        self.st.publish(LiveEvent::Metrics {
            host: self.collector.host_id.clone(),
            origin: Origin::Collector,
            host_metrics,
            sources,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn bearer_parsing() {
        let mut h = HeaderMap::new();
        assert_eq!(bearer(&h), None);
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer lhc_x"),
        );
        assert_eq!(bearer(&h), Some("lhc_x"));
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("bearer  lhc_y "),
        );
        assert_eq!(bearer(&h), Some("lhc_y"));
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        assert_eq!(bearer(&h), None);
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer "));
        assert_eq!(bearer(&h), None);
    }

    #[test]
    fn truncate_on_char_boundary() {
        assert_eq!(truncate("abc", 2), "ab");
        assert_eq!(truncate("éé", 3), "é");
        assert_eq!(truncate("x", 10), "x");
    }

    #[test]
    fn grouping_keeps_first_seen_and_line_order() {
        use loghub_proto::{Level, Stream};
        let line = |text: &str| LogLine {
            source: String::new(),
            ts_ms: 1,
            level: Level::Info,
            stream: Stream::Stdout,
            text: text.into(),
        };
        let rows = vec![
            (SourceId(2), line("a")),
            (SourceId(1), line("b")),
            (SourceId(2), line("c")),
        ];
        let groups = group_by_source(vec![10, 11, 12], rows);
        let shape: Vec<(i64, Vec<(i64, &str)>)> = groups
            .iter()
            .map(|(s, ls)| (s.0, ls.iter().map(|l| (l.id, l.text.as_str())).collect()))
            .collect();
        assert_eq!(
            shape,
            vec![(2, vec![(10, "a"), (12, "c")]), (1, vec![(11, "b")])]
        );
    }
}
