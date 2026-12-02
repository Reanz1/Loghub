//! Listen mode: the hub opens TCP+TLS to the collector.
//!
//! The collector is the TLS server and requires the hub's certificate as the
//! client certificate. On the accepted stream it then runs the normal WebSocket
//! *client* handshake (bearer token, `Hello`, await `Welcome`) and streams with
//! the shared [`link::pump`]. A newer connection that reaches `Welcome`
//! replaces the current session.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use loghub_proto::CollectorConfig;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio_rustls::{TlsAcceptor, rustls};
use tokio_tungstenite::WebSocketStream;

use crate::link::{self, PumpEnd};
use crate::outbox::Outbox;

/// At most this many sockets at a time, from `accept` until their session ends.
pub const MAX_CONNS: usize = 2;
/// Time limit for the TLS handshake of an accepted socket.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// The accepted TLS stream the hub connected on.
pub type HubStream = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;

/// Settings of the listen-mode accept loop.
pub struct ListenConfig {
    /// Accepted peer addresses; empty accepts any.
    pub allow_from: Vec<IpAddr>,
    /// From [`loghub_tls::listener_server_config`].
    pub tls: Arc<rustls::ServerConfig>,
    pub token: String,
    pub hostname: String,
    pub handshake_timeout: Duration,
}

/// A hub connection that reached `Welcome`, ready to stream.
pub struct Ready {
    pub ws: WebSocketStream<HubStream>,
    pub host_id: String,
    _permit: OwnedSemaphorePermit,
}

/// Whether `peer` may connect: any peer if `allow_from` is empty, otherwise
/// only listed addresses. IPv4-mapped IPv6 (`::ffff:a.b.c.d`, as seen on a
/// `[::]` listener) matches the plain IPv4 address.
pub fn allowed(allow_from: &[IpAddr], peer: IpAddr) -> bool {
    let peer = peer.to_canonical();
    allow_from.is_empty() || allow_from.iter().any(|a| a.to_canonical() == peer)
}

/// Accepts hub connections and hands each one that reaches `Welcome` to
/// `ready_tx`. Per socket: allow-list check, then a free slot (of
/// [`MAX_CONNS`]), else it is closed at once; then TLS (bounded by
/// `handshake_timeout`), the WebSocket upgrade with the token, and `Welcome`.
/// Remote failures are logged and never end the loop. Returns once `ready_tx`
/// is closed (the session loop is gone).
pub async fn accept_loop(
    listener: TcpListener,
    cfg: ListenConfig,
    config_tx: watch::Sender<CollectorConfig>,
    ready_tx: mpsc::Sender<Ready>,
) {
    let cfg = Arc::new(cfg);
    let acceptor = TlsAcceptor::from(cfg.tls.clone());
    let slots = Arc::new(Semaphore::new(MAX_CONNS));
    loop {
        let accepted = tokio::select! {
            r = listener.accept() => r,
            _ = ready_tx.closed() => return,
        };
        let (tcp, peer) = match accepted {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(error = %e, "accept failed; retrying in 1 s");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        if !allowed(&cfg.allow_from, peer.ip()) {
            tracing::debug!(%peer, "connection from an address not in allow_from closed");
            continue;
        }
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            tracing::debug!(%peer, "connection closed: {MAX_CONNS} connections already open");
            continue;
        };
        tokio::spawn(handshake(
            tcp,
            peer,
            acceptor.clone(),
            cfg.clone(),
            config_tx.clone(),
            ready_tx.clone(),
            permit,
        ));
    }
}

/// TLS, upgrade and `Welcome` on one accepted socket; sends the result to
/// `ready_tx`. Failures are logged with the peer address (never the token).
async fn handshake(
    tcp: TcpStream,
    peer: SocketAddr,
    acceptor: TlsAcceptor,
    cfg: Arc<ListenConfig>,
    config_tx: watch::Sender<CollectorConfig>,
    ready_tx: mpsc::Sender<Ready>,
    permit: OwnedSemaphorePermit,
) {
    let tls = match tokio::time::timeout(cfg.handshake_timeout, acceptor.accept(tcp)).await {
        Ok(Ok(tls)) => tls,
        Ok(Err(e)) => {
            tracing::warn!(%peer, error = %e, "hub connection: TLS handshake failed");
            return;
        }
        Err(_) => {
            tracing::warn!(%peer, "hub connection: TLS handshake timed out");
            return;
        }
    };
    let cipher = tls
        .get_ref()
        .1
        .negotiated_cipher_suite()
        .map(|c| format!("{:?}", c.suite()))
        .unwrap_or_default();
    let mut ws = match link::upgrade(tls, &cfg.token, &cfg.hostname, cipher.clone()).await {
        Ok(ws) => ws,
        Err(e) => {
            tracing::warn!(%peer, error = %e, "hub connection: WebSocket upgrade failed");
            return;
        }
    };
    let host_id = match link::await_welcome(&mut ws, |c| {
        let _ = config_tx.send(c);
    })
    .await
    {
        Ok(id) => id,
        Err(e) => {
            tracing::warn!(%peer, error = %e, "hub connection: no welcome");
            return;
        }
    };
    tracing::info!(%peer, %host_id, %cipher, "hub connected");
    let _ = ready_tx
        .send(Ready {
            ws,
            host_id,
            _permit: permit,
        })
        .await;
}

/// Resolves once `stop` holds `true`; never if its sender is gone.
async fn stop_requested(stop: &mut watch::Receiver<bool>) {
    if stop.wait_for(|v| *v).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Streams the outbox over one hub session at a time. A newer [`Ready`]
/// replaces the current session between sends; when a session ends it waits
/// for the next one.
///
/// Returns when `stop` turns `true`, after flushing the outbox to the current
/// session if there is one. If `ready_rx` closes (the accept loop is gone),
/// the current session keeps running until it ends, then this returns.
pub async fn session_loop(
    mut ready_rx: mpsc::Receiver<Ready>,
    outbox: Arc<Mutex<Outbox>>,
    notify: Arc<Notify>,
    config_tx: watch::Sender<CollectorConfig>,
    mut stop: watch::Receiver<bool>,
) {
    let mut next: Option<Ready> = None;
    let mut rx_open = true;
    // Set when the same session continues after the ready channel closed.
    let mut resumed = false;
    loop {
        let mut ready = match next.take() {
            Some(r) => r,
            None => tokio::select! {
                r = ready_rx.recv() => match r {
                    Some(r) => r,
                    None => return,
                },
                _ = stop_requested(&mut stop) => return,
            },
        };
        if !resumed {
            tracing::info!(host_id = %ready.host_id, "hub session started");
        }
        resumed = false;
        let newer = async {
            if rx_open {
                ready_rx.recv().await
            } else {
                std::future::pending().await
            }
        };
        let end = link::pump(
            &mut ready.ws,
            &outbox,
            &notify,
            &config_tx,
            Some(stop.clone()),
            link::READ_IDLE_TIMEOUT,
            newer,
        )
        .await;
        match end {
            Ok(PumpEnd::Stopped) => return,
            Ok(PumpEnd::Interrupted(Some(newer))) => {
                tracing::info!("a newer hub connection replaces the current session");
                next = Some(newer);
            }
            Ok(PumpEnd::Interrupted(None)) => {
                // The accept loop is gone: keep this session until it ends.
                rx_open = false;
                resumed = true;
                next = Some(ready);
            }
            Ok(PumpEnd::Closed) => tracing::info!("hub closed the session"),
            Err(e) => tracing::warn!(error = %e, "hub session ended"),
        }
    }
}

#[cfg(test)]
#[allow(clippy::result_large_err)] // callback signature is dictated by tungstenite
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use loghub_proto::{CollectorMsg, HubMsg, Level, LogLine, Stream};
    use loghub_tls::{
        Fingerprint, PeerPin, Strength, dialer_client_config, listener_server_config,
    };
    use tokio::io::AsyncReadExt;
    use tokio::task::JoinHandle;
    use tokio_rustls::TlsConnector;
    use tokio_rustls::rustls::pki_types::ServerName;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
    use tokio_tungstenite::tungstenite::http::StatusCode;

    const T: Duration = Duration::from_secs(3);

    struct Keys {
        cert: Vec<u8>,
        key: Vec<u8>,
    }

    fn keys(name: &str) -> Keys {
        let ck = rcgen::generate_simple_self_signed(vec![name.to_string()]).unwrap();
        Keys {
            cert: ck.cert.der().to_vec(),
            key: ck.signing_key.serialize_der(),
        }
    }

    struct Setup {
        addr: SocketAddr,
        hub: Keys,
        config_tx: watch::Sender<CollectorConfig>,
        ready_rx: mpsc::Receiver<Ready>,
    }

    /// Collector listening on 127.0.0.1, trusting a fresh hub certificate.
    async fn start(allow_from: Vec<IpAddr>) -> Setup {
        let hub = keys("loghub-hub");
        let me = keys("loghub-collector");
        let tls = listener_server_config(me.cert, me.key, Fingerprint::of_der(&hub.cert)).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (config_tx, _) = watch::channel(CollectorConfig::default());
        let (ready_tx, ready_rx) = mpsc::channel(1);
        let cfg = ListenConfig {
            allow_from,
            tls,
            token: "tok123".into(),
            hostname: "guest1".into(),
            handshake_timeout: Duration::from_millis(300),
        };
        tokio::spawn(accept_loop(listener, cfg, config_tx.clone(), ready_tx));
        Setup {
            addr,
            hub,
            config_tx,
            ready_rx,
        }
    }

    struct Session {
        outbox: Arc<Mutex<Outbox>>,
        notify: Arc<Notify>,
        stop_tx: watch::Sender<bool>,
        task: JoinHandle<()>,
    }

    fn run_sessions(
        ready_rx: mpsc::Receiver<Ready>,
        config_tx: watch::Sender<CollectorConfig>,
    ) -> Session {
        let outbox = Arc::new(Mutex::new(Outbox::new(1 << 20)));
        let notify = Arc::new(Notify::new());
        let (stop_tx, stop_rx) = watch::channel(false);
        let task = tokio::spawn(session_loop(
            ready_rx,
            outbox.clone(),
            notify.clone(),
            config_tx,
            stop_rx,
        ));
        Session {
            outbox,
            notify,
            stop_tx,
            task,
        }
    }

    impl Session {
        /// Queues a line without waking the flush.
        fn queue(&self, text: &str) {
            self.outbox.lock().unwrap().push_line(LogLine {
                source: "docker:x".into(),
                ts_ms: 1,
                level: Level::Info,
                stream: Stream::Stdout,
                text: text.into(),
            });
        }

        fn push(&self, text: &str) {
            self.queue(text);
            self.notify.notify_one();
        }
    }

    type HubWs = WebSocketStream<tokio_rustls::client::TlsStream<TcpStream>>;

    struct FakeHub {
        ws: HubWs,
        auth: Option<String>,
        hello: CollectorMsg,
    }

    async fn hub_tls(
        addr: SocketAddr,
        k: &Keys,
    ) -> std::io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let cfg = dialer_client_config(
            k.cert.clone(),
            k.key.clone(),
            Strength::Auto,
            PeerPin::FirstUse,
        )
        .unwrap();
        let tcp = TcpStream::connect(addr).await?;
        TlsConnector::from(cfg)
            .connect(ServerName::try_from("loghub-collector").unwrap(), tcp)
            .await
    }

    /// Dials the collector like the hub: TLS, accept the upgrade, read
    /// `Hello`, send `Welcome { host_id: "h1" }`.
    async fn hub_connect(addr: SocketAddr, k: &Keys) -> Result<FakeHub, String> {
        let tls = hub_tls(addr, k).await.map_err(|e| e.to_string())?;
        let auth = Arc::new(Mutex::new(None::<String>));
        let auth2 = auth.clone();
        let mut ws = accept_hdr_async(tls, move |req: &Request, resp: Response| {
            *auth2.lock().unwrap() = req
                .headers()
                .get("authorization")
                .map(|v| v.to_str().unwrap().to_string());
            Ok(resp)
        })
        .await
        .map_err(|e| e.to_string())?;
        let hello = match ws.next().await {
            Some(Ok(Message::Text(t))) => serde_json::from_str(&t).unwrap(),
            m => return Err(format!("expected Hello, got {m:?}")),
        };
        let welcome = serde_json::to_string(&HubMsg::Welcome {
            host_id: "h1".into(),
        })
        .unwrap();
        ws.send(Message::text(welcome))
            .await
            .map_err(|e| e.to_string())?;
        let auth = auth.lock().unwrap().take();
        Ok(FakeHub { ws, auth, hello })
    }

    /// Log texts of the next `Logs` message; panics if the stream ends first.
    async fn next_logs(ws: &mut HubWs) -> Vec<String> {
        let read = async {
            while let Some(Ok(m)) = ws.next().await {
                if let Message::Text(t) = m
                    && let Ok(CollectorMsg::Logs { lines }) = serde_json::from_str(&t)
                {
                    return lines.into_iter().map(|l| l.text).collect();
                }
            }
            panic!("stream ended before Logs");
        };
        tokio::time::timeout(T, read).await.expect("Logs in time")
    }

    /// Waits until the peer closes `s`; returns whether it did within `within`.
    async fn closed_within(s: &mut TcpStream, within: Duration) -> bool {
        let mut buf = [0u8; 64];
        matches!(
            tokio::time::timeout(within, s.read(&mut buf)).await,
            Ok(Ok(0) | Err(_))
        )
    }

    async fn recv_ready(rx: &mut mpsc::Receiver<Ready>) -> Ready {
        tokio::time::timeout(T, rx.recv())
            .await
            .expect("Ready in time")
            .expect("channel open")
    }

    #[test]
    fn allowed_rules() {
        let v4: IpAddr = "192.0.2.10".parse().unwrap();
        let mapped: IpAddr = "::ffff:192.0.2.10".parse().unwrap();
        let other: IpAddr = "192.0.2.11".parse().unwrap();
        let v6: IpAddr = "2001:db8::1".parse().unwrap();
        assert!(allowed(&[], v4));
        assert!(allowed(&[], v6));
        assert!(allowed(&[v4], v4));
        assert!(allowed(&[v4], mapped));
        assert!(allowed(&[mapped], v4));
        assert!(!allowed(&[v4], other));
        assert!(!allowed(&[v4], v6));
        assert!(allowed(&[v6], v6));
    }

    #[tokio::test]
    async fn peer_outside_allow_from_is_closed_before_tls() {
        let mut s = start(vec!["192.0.2.10".parse().unwrap()]).await;
        let r = tokio::time::timeout(T, hub_tls(s.addr, &s.hub))
            .await
            .unwrap();
        assert!(r.is_err(), "TLS handshake must fail");
        let ready = tokio::time::timeout(Duration::from_millis(300), s.ready_rx.recv()).await;
        assert!(ready.is_err(), "no Ready");
    }

    #[tokio::test]
    async fn hub_with_pinned_cert_gets_token_and_lines() {
        let s = start(vec!["127.0.0.1".parse().unwrap()]).await;
        let sess = run_sessions(s.ready_rx, s.config_tx);
        let mut hub = tokio::time::timeout(T, hub_connect(s.addr, &s.hub))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hub.auth.as_deref(), Some("Bearer tok123"));
        match &hub.hello {
            CollectorMsg::Hello {
                hostname, cipher, ..
            } => {
                assert_eq!(hostname, "guest1");
                assert!(cipher.starts_with("TLS13_"), "{cipher}");
            }
            m => panic!("expected Hello, got {m:?}"),
        }
        sess.push("hello world");
        assert_eq!(
            next_logs(&mut hub.ws).await,
            vec!["hello world".to_string()]
        );
    }

    #[tokio::test]
    async fn wrong_hub_cert_never_receives_the_token() {
        let mut s = start(vec![]).await;
        let other = keys("loghub-hub");
        // TLS 1.3: the client may finish its side before the server refuses
        // its certificate, so the connect itself can succeed.
        if let Ok(Ok(mut tls)) = tokio::time::timeout(T, hub_tls(s.addr, &other)).await {
            let mut buf = [0u8; 1024];
            let r = tokio::time::timeout(T, tls.read(&mut buf)).await.unwrap();
            assert!(matches!(r, Ok(0) | Err(_)), "got bytes: {r:?}");
        }
        let _hub = tokio::time::timeout(T, hub_connect(s.addr, &s.hub))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(recv_ready(&mut s.ready_rx).await.host_id, "h1");
    }

    #[tokio::test]
    async fn third_connection_is_closed_at_once() {
        let mut s = start(vec![]).await;
        let mut idle1 = TcpStream::connect(s.addr).await.unwrap();
        let mut idle2 = TcpStream::connect(s.addr).await.unwrap();
        let mut third = TcpStream::connect(s.addr).await.unwrap();
        assert!(closed_within(&mut third, Duration::from_secs(1)).await);
        // Closed for lack of a slot, not by the 300 ms handshake limit.
        let mut buf = [0u8; 8];
        assert!(
            matches!(idle1.try_read(&mut buf), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "idle connections still hold their slots"
        );
        assert!(closed_within(&mut idle1, T).await);
        assert!(closed_within(&mut idle2, T).await);
        let _hub = tokio::time::timeout(T, hub_connect(s.addr, &s.hub))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(recv_ready(&mut s.ready_rx).await.host_id, "h1");
    }

    #[tokio::test]
    async fn stalled_handshake_times_out() {
        let s = start(vec![]).await;
        let mut c = TcpStream::connect(s.addr).await.unwrap();
        let t0 = std::time::Instant::now();
        assert!(closed_within(&mut c, T).await);
        let took = t0.elapsed();
        assert!(took >= Duration::from_millis(250), "{took:?}");
        assert!(took < Duration::from_secs(2), "{took:?}");
    }

    #[tokio::test]
    async fn newer_hub_connection_replaces_the_current_one() {
        let s = start(vec![]).await;
        let sess = run_sessions(s.ready_rx, s.config_tx);
        let mut a = tokio::time::timeout(T, hub_connect(s.addr, &s.hub))
            .await
            .unwrap()
            .unwrap();
        sess.push("one");
        assert_eq!(next_logs(&mut a.ws).await, vec!["one".to_string()]);

        let mut b = tokio::time::timeout(T, hub_connect(s.addr, &s.hub))
            .await
            .unwrap()
            .unwrap();
        let a_ended = async {
            let mut texts = Vec::new();
            while let Some(Ok(m)) = a.ws.next().await {
                if let Message::Text(t) = m {
                    texts.push(t.to_string());
                }
            }
            texts
        };
        let a_got = tokio::time::timeout(T, a_ended)
            .await
            .expect("A's stream ended");
        assert!(a_got.iter().all(|t| !t.contains("\"two\"")), "{a_got:?}");

        sess.push("two");
        assert_eq!(next_logs(&mut b.ws).await, vec!["two".to_string()]);
    }

    #[tokio::test]
    async fn http_401_from_hub_keeps_listening() {
        let mut s = start(vec![]).await;
        let tls = tokio::time::timeout(T, hub_tls(s.addr, &s.hub))
            .await
            .unwrap()
            .unwrap();
        let refused = accept_hdr_async(tls, |_: &Request, _: Response| {
            let mut r = ErrorResponse::new(Some("no".to_string()));
            *r.status_mut() = StatusCode::UNAUTHORIZED;
            Err(r)
        })
        .await;
        assert!(refused.is_err());
        let _hub = tokio::time::timeout(T, hub_connect(s.addr, &s.hub))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(recv_ready(&mut s.ready_rx).await.host_id, "h1");
        assert!(s.ready_rx.try_recv().is_err(), "only the good hub is Ready");
    }

    #[tokio::test]
    async fn stop_with_a_session_flushes_then_returns() {
        let s = start(vec![]).await;
        let sess = run_sessions(s.ready_rx, s.config_tx);
        let mut hub = tokio::time::timeout(T, hub_connect(s.addr, &s.hub))
            .await
            .unwrap()
            .unwrap();
        // Make sure the session is live before stopping it.
        sess.push("first");
        assert_eq!(next_logs(&mut hub.ws).await, vec!["first".to_string()]);
        sess.queue("last");
        sess.stop_tx.send_replace(true);
        assert_eq!(next_logs(&mut hub.ws).await, vec!["last".to_string()]);
        tokio::time::timeout(T, sess.task)
            .await
            .expect("session_loop returned")
            .unwrap();
    }

    #[tokio::test]
    async fn stop_without_a_session_returns() {
        let s = start(vec![]).await;
        let sess = run_sessions(s.ready_rx, s.config_tx);
        sess.stop_tx.send_replace(true);
        tokio::time::timeout(T, sess.task)
            .await
            .expect("session_loop returned")
            .unwrap();
    }
}
