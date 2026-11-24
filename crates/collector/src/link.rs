//! Collector -> hub WebSocket link: one connection lifetime per [`run`] call.
//!
//! The outbox is a `std::sync::Mutex`; it is never held across an `.await`.
//! Batches taken from the outbox are removed; if sending fails, the lines of
//! that batch are counted as dropped and reported to the hub after the next
//! connect (phase 1 has no ack protocol).

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use loghub_proto::{CollectorConfig, CollectorMsg, HubMsg, PROTOCOL_VERSION};
use loghub_tls::{Fingerprint, pinned_client_config};
use tokio::net::TcpStream;
use tokio::sync::{Notify, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, header::AUTHORIZATION};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
};
use url::Url;

use crate::lock;
use crate::outbox::Outbox;

const WELCOME_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const FLUSH_INTERVAL: Duration = Duration::from_millis(250);
const BATCH_LINES: usize = 500;
/// The hub pings every 30 s; silence this long means the link is dead.
pub const READ_IDLE_TIMEOUT: Duration = Duration::from_secs(75);

#[derive(Clone)]
pub struct LinkConfig {
    /// `wss://host:port`; `/ingest/v1` is appended.
    pub hub_url: Url,
    pub token: String,
    pub pin: Fingerprint,
    pub hostname: String,
}

/// `Rejected`: retrying with the same settings cannot work (bad token, pin
/// mismatch, protocol unsupported). `Transport`: retry with backoff.
#[derive(Debug)]
pub enum LinkError {
    Rejected(String),
    Transport(String),
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LinkError::Rejected(m) => write!(f, "rejected by hub: {m}"),
            LinkError::Transport(m) => write!(f, "transport error: {m}"),
        }
    }
}

impl std::error::Error for LinkError {}

fn transport(e: impl fmt::Display) -> LinkError {
    LinkError::Transport(e.to_string())
}

fn hub_error(code: String, message: String) -> LinkError {
    if code == "protocol_unsupported" {
        LinkError::Rejected(format!("{code}: {message}"))
    } else {
        LinkError::Transport(format!("hub error {code}: {message}"))
    }
}

fn classify_connect(e: WsError) -> LinkError {
    if let WsError::Http(resp) = &e {
        let code = resp.status().as_u16();
        if code == 401 || code == 403 {
            return LinkError::Rejected(format!("HTTP {code} on upgrade"));
        }
    }
    let text = e.to_string();
    // Pin mismatch surfaces as a rustls error, usually wrapped in an io error.
    if text.contains(loghub_tls::MISMATCH_TEXT) {
        return LinkError::Rejected(text);
    }
    LinkError::Transport(text)
}

/// Drop counts and log lines in `unsent`, as `(counts, lines)`.
fn lost(unsent: &[CollectorMsg]) -> (u64, u64) {
    unsent.iter().fold((0u64, 0u64), |(c, l), m| match m {
        CollectorMsg::Dropped { count } => (c + count, l),
        CollectorMsg::Logs { lines } => (c, l + lines.len() as u64),
        _ => (c, l),
    })
}

fn send_text(msg: &CollectorMsg) -> Result<Message, LinkError> {
    serde_json::to_string(msg)
        .map(Message::text)
        .map_err(transport)
}

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Connects (pinned TLS, bearer token) and sends `Hello`.
async fn open(cfg: &LinkConfig) -> Result<Ws, LinkError> {
    if cfg.hub_url.scheme() != "wss" {
        return Err(LinkError::Rejected(format!(
            "hub URL scheme must be wss, got {}",
            cfg.hub_url.scheme()
        )));
    }
    let url = format!("{}/ingest/v1", cfg.hub_url.as_str().trim_end_matches('/'));
    let mut req = url.into_client_request().map_err(transport)?;
    let auth = HeaderValue::from_str(&format!("Bearer {}", cfg.token))
        .map_err(|_| LinkError::Rejected("token contains invalid header characters".into()))?;
    req.headers_mut().insert(AUTHORIZATION, auth);

    let connector = Connector::Rustls(pinned_client_config(cfg.pin));
    let (mut ws, _resp) = tokio::time::timeout(
        CONNECT_TIMEOUT,
        connect_async_tls_with_config(req, None, false, Some(connector)),
    )
    .await
    .map_err(|_| LinkError::Transport("connect timed out".into()))?
    .map_err(classify_connect)?;

    let cipher = match ws.get_ref() {
        MaybeTlsStream::Rustls(s) => s
            .get_ref()
            .1
            .negotiated_cipher_suite()
            .map(|c| format!("{:?}", c.suite()))
            .unwrap_or_default(),
        _ => String::new(),
    };
    tracing::info!(cipher = %cipher, "connected to hub");

    let hello = CollectorMsg::Hello {
        protocol: PROTOCOL_VERSION,
        collector_version: env!("CARGO_PKG_VERSION").to_string(),
        hostname: cfg.hostname.clone(),
        cipher,
    };
    ws.send(send_text(&hello)?).await.map_err(transport)?;
    Ok(ws)
}

/// Waits (up to `WELCOME_TIMEOUT`) for `Welcome`, passing any earlier `Config`
/// push to `on_config`. Returns the host id.
async fn await_welcome(
    ws: &mut Ws,
    mut on_config: impl FnMut(CollectorConfig),
) -> Result<String, LinkError> {
    let welcome = async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(t))) => match serde_json::from_str::<HubMsg>(&t) {
                    Ok(HubMsg::Welcome { host_id }) => return Ok(host_id),
                    Ok(HubMsg::Error { code, message }) => {
                        return Err(hub_error(code, message));
                    }
                    Ok(HubMsg::Config { config }) => on_config(config),
                    Err(e) => return Err(transport(format!("bad hub message: {e}"))),
                },
                Some(Ok(Message::Close(_))) | None => {
                    return Err(LinkError::Transport("closed before welcome".into()));
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(transport(e)),
            }
        }
    };
    tokio::time::timeout(WELCOME_TIMEOUT, welcome)
        .await
        .map_err(|_| LinkError::Transport("no welcome within 10 s".into()))?
}

/// Connects, sends `Hello`, waits for `Welcome`, closes. Returns the host id.
/// Never touches the outbox. Used by `check`.
pub async fn probe(cfg: &LinkConfig) -> Result<String, LinkError> {
    let mut ws = open(cfg).await?;
    let host_id = await_welcome(&mut ws, |_| {}).await?;
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.close(None)).await;
    Ok(host_id)
}

/// Runs one connection: connect, hello, welcome, then flush the outbox every
/// 250 ms or when notified, applying `Config` pushes. Only `wss://` URLs are
/// accepted; anything else is `Rejected` before any connection is made.
///
/// Returns `Ok(())` only when the hub closes the socket cleanly after
/// `Welcome`; a close before `Welcome` is `Err(Transport)`, and so is a hub
/// that sends nothing for [`READ_IDLE_TIMEOUT`]. Callers should reset their
/// backoff only for connections that stayed up for a while.
pub async fn run(
    cfg: &LinkConfig,
    outbox: Arc<Mutex<Outbox>>,
    notify: Arc<Notify>,
    config_tx: watch::Sender<CollectorConfig>,
) -> Result<(), LinkError> {
    run_inner(cfg, outbox, notify, config_tx, None, READ_IDLE_TIMEOUT).await
}

/// Like [`run`], but when `stop` turns `true` the outbox is flushed until it
/// is empty, the socket is closed and `Ok(())` is returned. The caller bounds
/// how long that final flush may take.
pub async fn run_until_stopped(
    cfg: &LinkConfig,
    outbox: Arc<Mutex<Outbox>>,
    notify: Arc<Notify>,
    config_tx: watch::Sender<CollectorConfig>,
    stop: watch::Receiver<bool>,
) -> Result<(), LinkError> {
    run_inner(
        cfg,
        outbox,
        notify,
        config_tx,
        Some(stop),
        READ_IDLE_TIMEOUT,
    )
    .await
}

/// Resolves once `stop` holds `true`; never when there is no stop channel
/// or its sender is gone.
async fn stop_requested(stop: &mut Option<watch::Receiver<bool>>) {
    if let Some(rx) = stop
        && rx.wait_for(|v| *v).await.is_ok()
    {
        return;
    }
    std::future::pending::<()>().await;
}

async fn run_inner(
    cfg: &LinkConfig,
    outbox: Arc<Mutex<Outbox>>,
    notify: Arc<Notify>,
    config_tx: watch::Sender<CollectorConfig>,
    mut stop: Option<watch::Receiver<bool>>,
    idle: Duration,
) -> Result<(), LinkError> {
    let mut ws = open(cfg).await?;

    let host_id = await_welcome(&mut ws, |c| {
        let _ = config_tx.send(c);
    })
    .await?;
    tracing::info!(host_id = %host_id, "hub accepted collector");

    let mut tick = tokio::time::interval(FLUSH_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_rx = tokio::time::Instant::now();
    loop {
        tokio::select! {
            incoming = ws.next() => {
                last_rx = tokio::time::Instant::now();
                match incoming {
                    Some(Ok(Message::Text(t))) => match serde_json::from_str::<HubMsg>(&t) {
                        Ok(HubMsg::Config { config }) => {
                            let _ = config_tx.send(config);
                        }
                        Ok(HubMsg::Error { code, message }) => {
                            return Err(hub_error(code, message));
                        }
                        Ok(HubMsg::Welcome { .. }) => {}
                        Err(e) => tracing::warn!("ignoring bad hub message: {e}"),
                    },
                    Some(Ok(Message::Close(_))) | None => return Ok(()),
                    Some(Ok(_)) => {} // ping/pong handled by tungstenite
                    Some(Err(e)) => return Err(transport(e)),
                }
            }
            _ = tokio::time::sleep_until(last_rx + idle) => {
                return Err(LinkError::Transport(format!(
                    "no data from hub for {} s",
                    idle.as_secs_f32()
                )));
            }
            _ = stop_requested(&mut stop) => {
                while !lock(&outbox).is_empty() {
                    flush(&mut ws, &outbox, &notify).await?;
                }
                let _ = ws.close(None).await;
                return Ok(());
            }
            _ = tick.tick() => flush(&mut ws, &outbox, &notify).await?,
            _ = notify.notified() => flush(&mut ws, &outbox, &notify).await?,
        }
    }
}

async fn flush<S>(
    ws: &mut tokio_tungstenite::WebSocketStream<S>,
    outbox: &Mutex<Outbox>,
    notify: &Notify,
) -> Result<(), LinkError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (msgs, more) = {
        let mut o = lock(outbox);
        let msgs = o.drain(BATCH_LINES);
        (msgs, !o.is_empty())
    };
    for (i, m) in msgs.iter().enumerate() {
        let sent = match tokio::time::timeout(SEND_TIMEOUT, ws.send(send_text(m)?)).await {
            Ok(r) => r.map_err(transport),
            Err(_) => Err(LinkError::Transport("send timeout".into())),
        };
        if let Err(e) = sent {
            // The batch is gone from the outbox. Its lines (and any drop
            // count it carried) are reported as dropped after the reconnect,
            // so the hub learns about the gap instead of losing it silently.
            let (counts, lines) = lost(&msgs[i..]);
            let mut o = lock(outbox);
            o.restore_dropped(counts);
            o.lost_in_flight(lines);
            if lines > 0 {
                tracing::warn!(lines, "send failed; batch counted as dropped");
            }
            return Err(e);
        }
    }
    if more {
        // Come back soon without starving the read side.
        notify.notify_one();
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::result_large_err)] // callback signature is dictated by tungstenite
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use loghub_proto::{Level, LogLine, Stream};
    use loghub_tls::{Strength, server_config};
    use std::sync::Mutex as StdMutex;
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
    use tokio_tungstenite::tungstenite::http::StatusCode;

    struct TestServer {
        url: Url,
        pin: Fingerprint,
        listener: TcpListener,
        acceptor: TlsAcceptor,
    }

    async fn test_server() -> TestServer {
        let ck = rcgen::generate_simple_self_signed(vec!["loghub-hub".to_string()]).unwrap();
        let cert = ck.cert.der().to_vec();
        let pin = Fingerprint::of_der(&cert);
        let cfg = server_config(cert, ck.signing_key.serialize_der(), Strength::Auto).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("wss://{}", listener.local_addr().unwrap())).unwrap();
        TestServer {
            url,
            pin,
            listener,
            acceptor: TlsAcceptor::from(cfg),
        }
    }

    fn cfg(url: &Url, pin: Fingerprint) -> LinkConfig {
        LinkConfig {
            hub_url: url.clone(),
            token: "tok123".into(),
            pin,
            hostname: "guest1".into(),
        }
    }

    fn line(t: &str) -> LogLine {
        LogLine {
            source: "docker:x".into(),
            ts_ms: 1,
            level: Level::Info,
            stream: Stream::Stdout,
            text: t.into(),
        }
    }

    fn text(m: &impl serde::Serialize) -> Message {
        Message::text(serde_json::to_string(m).unwrap())
    }

    #[tokio::test]
    async fn link_happy_path() {
        let srv = test_server().await;
        let auth = Arc::new(StdMutex::new((None::<String>, None::<String>)));
        let auth2 = auth.clone();
        let (got_tx, got_rx) = tokio::sync::oneshot::channel::<Vec<CollectorMsg>>();
        let server = tokio::spawn({
            let acceptor = srv.acceptor.clone();
            let listener = srv.listener;
            async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let tls = acceptor.accept(tcp).await.unwrap();
                let mut ws = accept_hdr_async(tls, |req: &Request, resp: Response| {
                    let h = req
                        .headers()
                        .get("authorization")
                        .map(|v| v.to_str().unwrap().to_string());
                    auth2.lock().unwrap().0 = h;
                    auth2.lock().unwrap().1 = Some(req.uri().path().to_string());
                    Ok(resp)
                })
                .await
                .unwrap();
                let mut seen = Vec::new();
                let hello = ws.next().await.unwrap().unwrap();
                seen.push(serde_json::from_str::<CollectorMsg>(hello.to_text().unwrap()).unwrap());
                ws.send(text(&HubMsg::Welcome {
                    host_id: "h1".into(),
                }))
                .await
                .unwrap();
                ws.send(text(&HubMsg::Config {
                    config: CollectorConfig {
                        sample_interval_s: 7,
                        ..CollectorConfig::default()
                    },
                }))
                .await
                .unwrap();
                while let Some(Ok(m)) = ws.next().await {
                    if let Message::Text(t) = m {
                        let msg: CollectorMsg = serde_json::from_str(&t).unwrap();
                        let is_logs = matches!(msg, CollectorMsg::Logs { .. });
                        seen.push(msg);
                        if is_logs {
                            break;
                        }
                    }
                }
                got_tx.send(seen).unwrap();
            }
        });

        let outbox = Arc::new(Mutex::new(Outbox::new(1024)));
        let notify = Arc::new(Notify::new());
        let (config_tx, mut config_rx) = watch::channel(CollectorConfig::default());
        let lcfg = cfg(&srv.url, srv.pin);
        let client = tokio::spawn({
            let (o, n) = (outbox.clone(), notify.clone());
            async move { run(&lcfg, o, n, config_tx).await }
        });

        config_rx.changed().await.unwrap();
        assert_eq!(config_rx.borrow().sample_interval_s, 7);
        outbox.lock().unwrap().push_line(line("hello world"));
        notify.notify_one();

        let seen = tokio::time::timeout(Duration::from_secs(5), got_rx)
            .await
            .unwrap()
            .unwrap();
        match &seen[0] {
            CollectorMsg::Hello {
                protocol,
                cipher,
                hostname,
                ..
            } => {
                assert_eq!(*protocol, PROTOCOL_VERSION);
                assert_eq!(*protocol, 1);
                assert!(!cipher.is_empty());
                assert!(cipher.starts_with("TLS13_"), "{cipher}");
                assert_eq!(hostname, "guest1");
            }
            m => panic!("expected Hello, got {m:?}"),
        }
        match seen.last().unwrap() {
            CollectorMsg::Logs { lines } => assert_eq!(lines[0].text, "hello world"),
            m => panic!("expected Logs, got {m:?}"),
        }
        let (h, path) = auth.lock().unwrap().clone();
        assert_eq!(h.as_deref(), Some("Bearer tok123"));
        assert_eq!(path.as_deref(), Some("/ingest/v1"));
        server.await.unwrap();
        client.abort();
    }

    async fn run_once(lcfg: &LinkConfig) -> Result<(), LinkError> {
        let outbox = Arc::new(Mutex::new(Outbox::new(1024)));
        let (config_tx, _rx) = watch::channel(CollectorConfig::default());
        tokio::time::timeout(
            Duration::from_secs(10),
            run(lcfg, outbox, Arc::new(Notify::new()), config_tx),
        )
        .await
        .expect("run returned in time")
    }

    #[tokio::test]
    async fn link_http_401_is_rejected() {
        let srv = test_server().await;
        let lcfg = cfg(&srv.url, srv.pin);
        tokio::spawn(async move {
            let (tcp, _) = srv.listener.accept().await.unwrap();
            let tls = srv.acceptor.accept(tcp).await.unwrap();
            let _ = accept_hdr_async(tls, |_: &Request, _: Response| {
                let mut r = ErrorResponse::new(Some("no".to_string()));
                *r.status_mut() = StatusCode::UNAUTHORIZED;
                Err(r)
            })
            .await;
        });
        assert!(matches!(run_once(&lcfg).await, Err(LinkError::Rejected(_))));
    }

    #[tokio::test]
    async fn link_wrong_pin_is_rejected() {
        let srv = test_server().await;
        let wrong = Fingerprint::of_der(b"not the hub certificate");
        let lcfg = cfg(&srv.url, wrong);
        tokio::spawn(async move {
            let (tcp, _) = srv.listener.accept().await.unwrap();
            let _ = srv.acceptor.accept(tcp).await;
        });
        match run_once(&lcfg).await {
            Err(LinkError::Rejected(m)) => {
                assert!(m.contains("certificate fingerprint mismatch"), "{m}")
            }
            r => panic!("expected Rejected, got {r:?}"),
        }
    }

    #[tokio::test]
    async fn link_plain_ws_scheme_is_rejected_without_connecting() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("ws://{}", listener.local_addr().unwrap())).unwrap();
        let lcfg = cfg(&url, Fingerprint::of_der(b"x"));
        assert!(matches!(run_once(&lcfg).await, Err(LinkError::Rejected(_))));
        let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
        assert!(accepted.is_err(), "collector must not connect over ws://");
    }

    #[tokio::test]
    async fn link_close_before_welcome_is_transport_error() {
        let srv = test_server().await;
        let lcfg = cfg(&srv.url, srv.pin);
        tokio::spawn(async move {
            let (tcp, _) = srv.listener.accept().await.unwrap();
            let tls = srv.acceptor.accept(tcp).await.unwrap();
            let mut ws = accept_hdr_async(tls, |_: &Request, r: Response| Ok(r))
                .await
                .unwrap();
            let _ = ws.close(None).await;
        });
        assert!(matches!(
            run_once(&lcfg).await,
            Err(LinkError::Transport(_))
        ));
    }

    /// Accepts one collector, says Welcome, then runs `after` on the socket.
    fn serve_one<F, Fut>(srv: TestServer, after: F) -> tokio::task::JoinHandle<()>
    where
        F: FnOnce(WebSocketStream<tokio_rustls::server::TlsStream<TcpStream>>) -> Fut
            + Send
            + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        tokio::spawn(async move {
            let (tcp, _) = srv.listener.accept().await.unwrap();
            let tls = srv.acceptor.accept(tcp).await.unwrap();
            let mut ws = accept_hdr_async(tls, |_: &Request, r: Response| Ok(r))
                .await
                .unwrap();
            let _hello = ws.next().await;
            ws.send(text(&HubMsg::Welcome {
                host_id: "h1".into(),
            }))
            .await
            .unwrap();
            after(ws).await;
        })
    }

    #[tokio::test]
    async fn failed_batch_lines_count_as_dropped() {
        // A socket whose peer is gone: every send fails.
        let (a, b) = tokio::io::duplex(64);
        drop(b);
        let mut ws = WebSocketStream::from_raw_socket(
            a,
            tokio_tungstenite::tungstenite::protocol::Role::Client,
            None,
        )
        .await;
        let outbox = Mutex::new(Outbox::new(1 << 20));
        for t in ["a", "b", "c"] {
            outbox.lock().unwrap().push_line(line(t));
        }
        outbox.lock().unwrap().restore_dropped(2);
        assert!(flush(&mut ws, &outbox, &Notify::new()).await.is_err());
        let mut o = outbox.lock().unwrap();
        assert_eq!(o.dropped(), 3);
        // The earlier count and the three lost lines, reported together.
        assert_eq!(o.drain(100), vec![CollectorMsg::Dropped { count: 5 }]);
    }

    #[tokio::test]
    async fn silent_hub_is_a_transport_error_after_read_idle() {
        let srv = test_server().await;
        let lcfg = cfg(&srv.url, srv.pin);
        let server = serve_one(srv, |ws| async move {
            // Say nothing more, but keep the socket open.
            tokio::time::sleep(Duration::from_secs(30)).await;
            drop(ws);
        });
        let outbox = Arc::new(Mutex::new(Outbox::new(1024)));
        let (config_tx, _rx) = watch::channel(CollectorConfig::default());
        let started = std::time::Instant::now();
        let r = tokio::time::timeout(
            Duration::from_secs(10),
            run_inner(
                &lcfg,
                outbox,
                Arc::new(Notify::new()),
                config_tx,
                None,
                Duration::from_millis(500),
            ),
        )
        .await
        .expect("idle timeout fired");
        match r {
            Err(LinkError::Transport(m)) => assert!(m.contains("no data from hub"), "{m}"),
            r => panic!("expected Transport, got {r:?}"),
        }
        assert!(started.elapsed() >= Duration::from_millis(500));
        server.abort();
    }

    #[tokio::test]
    async fn stop_flushes_the_outbox_then_closes() {
        let srv = test_server().await;
        let lcfg = cfg(&srv.url, srv.pin);
        let (got_tx, got_rx) = tokio::sync::oneshot::channel::<Vec<String>>();
        let _server = serve_one(srv, |mut ws| async move {
            let mut texts = Vec::new();
            while let Some(Ok(m)) = ws.next().await {
                match m {
                    Message::Text(t) => {
                        if let Ok(CollectorMsg::Logs { lines }) = serde_json::from_str(&t) {
                            texts.extend(lines.into_iter().map(|l| l.text));
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            let _ = got_tx.send(texts);
        });
        let outbox = Arc::new(Mutex::new(Outbox::new(1 << 30)));
        let (config_tx, _rx) = watch::channel(CollectorConfig::default());
        let (stop_tx, stop_rx) = watch::channel(false);
        let client = tokio::spawn({
            let o = outbox.clone();
            async move { run_until_stopped(&lcfg, o, Arc::new(Notify::new()), config_tx, stop_rx).await }
        });
        // More than one batch, queued without a notify, then stop at once.
        for i in 0..1200 {
            outbox.lock().unwrap().push_line(line(&format!("l{i}")));
        }
        stop_tx.send_replace(true);
        let r = tokio::time::timeout(Duration::from_secs(3), client)
            .await
            .expect("stopped in time")
            .unwrap();
        assert!(r.is_ok(), "{r:?}");
        let texts = tokio::time::timeout(Duration::from_secs(3), got_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(texts.len(), 1200);
        assert!(outbox.lock().unwrap().is_empty());
    }
}
