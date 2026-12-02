//! `run`: wires sources, masking, outbox and the hub link together.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use loghub_mask::{BlockState, Masker, clamp_len};
use loghub_proto::{CollectorConfig, ContainerMetrics, LogLine, MaskRuleSpec, SourceInfo};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::backoff::Backoff;
use crate::config::{Config, LinkMode};
use crate::docker::{DockerSource, SourceEvent};
use crate::files;
use crate::host::HostSampler;
use crate::link::{self, LinkConfig, LinkError};
use crate::listen::{self, ListenConfig, Ready};
use crate::outbox::Outbox;
use crate::positions::Positions;
use crate::{identity, lock};

/// Offline buffer: 50 MiB, charged per line by `outbox::line_cost`.
pub const OUTBOX_BYTES: usize = 52_428_800;
const POSITIONS_SAVE_EVERY: Duration = Duration::from_secs(5);
/// On SIGTERM, how long the final outbox flush may take before exit.
const STOP_FLUSH_CAP: Duration = Duration::from_secs(3);
const STABLE_AFTER: Duration = Duration::from_secs(30);

pub const EXIT_OK: u8 = 0;
pub const EXIT_FAILURE: u8 = 1;
pub const EXIT_CONFIG: u8 = 2;
pub const EXIT_REJECTED: u8 = 3;

/// Masks `line.text` (state per source key), clamps it to `MAX_LINE_BYTES`,
/// then buffers it. Nothing reaches the outbox unmasked, and the clamp comes
/// after masking so a cut cannot hide a secret from its rule.
pub fn ingest_line(
    masker: &Masker,
    states: &mut HashMap<String, BlockState>,
    outbox: &Mutex<Outbox>,
    mut line: LogLine,
) {
    let state = states.entry(line.source.clone()).or_default();
    let masked = masker.mask(state, &line.text);
    line.text = clamp_len(&masked).into_owned();
    lock(outbox).push_line(line);
}

/// Rebuilds `masker` when `wanted` differs from the applied rules. An invalid
/// rule logs a warning and keeps the previous masker (never no masking).
pub fn update_masker(
    masker: &mut Masker,
    applied: &mut Vec<MaskRuleSpec>,
    wanted: &[MaskRuleSpec],
) {
    if applied.as_slice() == wanted {
        return;
    }
    match Masker::with_custom(wanted) {
        Ok(m) => {
            *masker = m;
            *applied = wanted.to_vec();
            tracing::info!(rules = wanted.len(), "custom mask rules applied");
        }
        Err(e) => {
            tracing::warn!(error = %e, "custom mask rules rejected; keeping previous rules");
            // Remember the attempt so the warning is not repeated per push.
            *applied = wanted.to_vec();
        }
    }
}

/// Link loop with backoff. Returns the reason when the hub rejects us, or
/// `None` once `stop` is set (after a final flush if a link was up).
async fn link_loop(
    cfg: LinkConfig,
    outbox: Arc<Mutex<Outbox>>,
    notify: Arc<Notify>,
    config_tx: watch::Sender<CollectorConfig>,
    mut stop: watch::Receiver<bool>,
) -> Option<String> {
    let mut backoff = Backoff::new();
    loop {
        let started = Instant::now();
        let res = link::run_until_stopped(
            &cfg,
            outbox.clone(),
            notify.clone(),
            config_tx.clone(),
            stop.clone(),
        )
        .await;
        if *stop.borrow() {
            return None;
        }
        match res {
            Ok(()) => tracing::info!("hub closed the connection"),
            Err(LinkError::Rejected(m)) => return Some(m),
            Err(LinkError::Transport(m)) => tracing::warn!(error = %m, "hub link failed"),
        }
        if started.elapsed() >= STABLE_AFTER {
            backoff.reset();
        }
        tokio::select! {
            _ = tokio::time::sleep(backoff.next_delay()) => {}
            _ = stop.wait_for(|v| *v) => return None,
        }
    }
}

async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).ok();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = async {
            match term.as_mut() {
                Some(s) => { s.recv().await; }
                None => std::future::pending::<()>().await,
            }
        } => {}
    }
}

/// Everything the listen arm needs, ready before any task starts.
struct ListenSetup {
    listener: tokio::net::TcpListener,
    cfg: ListenConfig,
}

/// Loads or creates the certificate and binds `addr`. The error text is
/// ready for the log.
async fn listen_setup(
    cfg: &Config,
    addr: std::net::SocketAddr,
    allow_from: &[std::net::IpAddr],
) -> Result<ListenSetup, String> {
    let id = identity::load_or_create(&cfg.state_dir)
        .map_err(|e| format!("cannot load or create the listen certificate: {e}"))?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("cannot listen on {addr}: {e}"))?;
    let tls = loghub_tls::listener_server_config(id.cert_der, id.key_der, cfg.fingerprint)
        .map_err(|e| format!("cannot build the listen TLS config: {e}"))?;
    tracing::info!(
        address = %listener.local_addr().unwrap_or(addr),
        certificate = %id.fingerprint,
        allow_from_set = !allow_from.is_empty(),
        "listening for the hub"
    );
    if allow_from.is_empty() {
        tracing::warn!("allow_from is empty: any address may connect; set it to the hub's IP");
    }
    Ok(ListenSetup {
        listener,
        cfg: ListenConfig {
            allow_from: allow_from.to_vec(),
            tls,
            token: cfg.token.clone(),
            hostname: crate::host::hostname(),
            handshake_timeout: listen::HANDSHAKE_TIMEOUT,
        },
    })
}

/// Runs until SIGTERM / Ctrl-C (exit 0) or a hub rejection (exit 3, dial mode only).
pub async fn run(cfg: Config) -> u8 {
    if let Err(e) = std::fs::create_dir_all(&cfg.state_dir) {
        tracing::error!(dir = %cfg.state_dir.display(), error = %e, "cannot create state_dir");
        return EXIT_FAILURE;
    }
    let listen = match &cfg.link {
        LinkMode::Listen { addr, allow_from } => {
            match listen_setup(&cfg, *addr, allow_from).await {
                Ok(l) => Some(l),
                Err(e) => {
                    tracing::error!("{e}");
                    return EXIT_FAILURE;
                }
            }
        }
        LinkMode::Dial { .. } => None,
    };
    // `None`: no Docker address is configured and the default socket is
    // missing, so wait for Docker (host stats meanwhile). A configured
    // address that does not exist stays a config error.
    let source = match DockerSource::connect(cfg.docker_host.as_deref()) {
        Ok(s) => Some(s),
        Err(e) if cfg.docker_host.is_none() && DockerSource::socket_missing(&e) => None,
        Err(e) => {
            tracing::error!(error = %e, "config: docker_host is not usable");
            return EXIT_CONFIG;
        }
    };
    let positions_path = cfg.state_dir.join("positions.json");
    let positions = Arc::new(Mutex::new(Positions::load(&positions_path)));
    let outbox = Arc::new(Mutex::new(Outbox::new(OUTBOX_BYTES)));
    let notify = Arc::new(Notify::new());

    let (config_tx, mut config_rx) = watch::channel(CollectorConfig::default());
    let (interval_tx, interval_rx) = watch::channel(CollectorConfig::default().sample_interval_s);
    let (ev_tx, mut ev_rx) = mpsc::channel(1024);

    let mut docker_task = match source {
        Some(s) => tokio::spawn(s.run(ev_tx.clone(), interval_rx, positions.clone())),
        None => tokio::spawn(DockerSource::connect_later_and_run(
            ev_tx.clone(),
            interval_rx,
            positions.clone(),
        )),
    };
    let updates_dir = std::path::PathBuf::from(files::UPDATES_DIR);
    let mut files_task = if files::allowed(&cfg.allow, &updates_dir) {
        tokio::spawn(files::run(
            updates_dir,
            cfg.state_dir.join("files.json"),
            ev_tx,
        ))
    } else {
        tracing::info!(
            dir = files::UPDATES_DIR,
            "update logs not followed: directory not in allow"
        );
        tokio::spawn(std::future::pending::<()>())
    };
    let (stop_tx, stop_rx) = watch::channel(false);
    let listening = listen.is_some();
    let (mut link_task, mut accept_task) = match (&cfg.link, listen) {
        (LinkMode::Dial { hub_url }, _) => {
            tracing::info!(hub = %hub_url, "collector started");
            let link_task = tokio::spawn(link_loop(
                cfg.link_config(hub_url),
                outbox.clone(),
                notify.clone(),
                config_tx,
                stop_rx,
            ));
            (link_task, tokio::spawn(std::future::pending::<()>()))
        }
        (_, Some(l)) => {
            let (ready_tx, ready_rx) = mpsc::channel::<Ready>(1);
            let accept_task = tokio::spawn(listen::accept_loop(
                l.listener,
                l.cfg,
                config_tx.clone(),
                ready_tx,
            ));
            let session =
                listen::session_loop(ready_rx, outbox.clone(), notify.clone(), config_tx, stop_rx);
            let link_task = tokio::spawn(async move {
                session.await;
                None
            });
            (link_task, accept_task)
        }
        (LinkMode::Listen { .. }, None) => unreachable!("listen setup runs in listen mode"),
    };

    let mut masker = Masker::builtin();
    let mut applied_rules: Vec<MaskRuleSpec> = Vec::new();
    let mut states: HashMap<String, BlockState> = HashMap::new();
    let mut sampler = HostSampler::new();
    let mut containers: Vec<ContainerMetrics> = Vec::new();
    // The hub gets one list: update logs first, then the containers.
    let mut docker_sources: Vec<SourceInfo> = Vec::new();
    let mut file_sources: Vec<SourceInfo> = Vec::new();
    let mut sample_tick = crate::ticker(CollectorConfig::default().sample_interval_s);
    let mut save_tick = tokio::time::interval(POSITIONS_SAVE_EVERY);
    save_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut config_open = true;
    let stop = shutdown_signal();
    tokio::pin!(stop);

    let code = loop {
        tokio::select! {
            _ = &mut stop => {
                tracing::info!("stop signal received");
                break EXIT_OK;
            }
            res = &mut link_task => {
                match res {
                    Ok(_) if listening => {
                        tracing::error!("hub session loop stopped");
                        break EXIT_FAILURE;
                    }
                    Ok(reason) => tracing::error!(
                        reason = %reason.unwrap_or_default(),
                        "hub rejected this collector"
                    ),
                    Err(e) => {
                        tracing::error!(error = %e, "link task failed");
                        break EXIT_FAILURE;
                    }
                }
                break EXIT_REJECTED;
            }
            ev = ev_rx.recv() => match ev {
                Some(SourceEvent::Line(line)) => {
                    ingest_line(&masker, &mut states, &outbox, line);
                    notify.notify_one();
                }
                Some(SourceEvent::Sources(s)) => {
                    docker_sources = s;
                    publish_sources(&outbox, &notify, &file_sources, &docker_sources);
                }
                Some(SourceEvent::Files(s)) => {
                    file_sources = s;
                    publish_sources(&outbox, &notify, &file_sources, &docker_sources);
                }
                Some(SourceEvent::Metrics(m)) => containers = m,
                None => {
                    tracing::error!("log sources stopped");
                    break EXIT_FAILURE;
                }
            },
            // Each task holds a sender, so a stopped one would not close the channel.
            _ = &mut docker_task => {
                tracing::error!("docker source stopped");
                break EXIT_FAILURE;
            }
            _ = &mut accept_task => {
                tracing::error!("hub listener stopped");
                break EXIT_FAILURE;
            }
            _ = &mut files_task => {
                tracing::error!("update log follower stopped");
                break EXIT_FAILURE;
            }
            changed = config_rx.changed(), if config_open => {
                if changed.is_err() {
                    config_open = false;
                    continue;
                }
                let new = config_rx.borrow_and_update().clone();
                update_masker(&mut masker, &mut applied_rules, &new.custom_mask_rules);
                let secs = new.sample_interval_s.max(1);
                if secs != *interval_tx.borrow() {
                    interval_tx.send_replace(secs);
                    sample_tick = crate::ticker(secs);
                }
            }
            _ = sample_tick.tick() => {
                let host = sampler.sample();
                lock(&outbox).set_metrics(host, std::mem::take(&mut containers));
                notify.notify_one();
            }
            _ = save_tick.tick() => save_positions(&positions, &positions_path),
        }
    };

    docker_task.abort();
    files_task.abort();
    accept_task.abort();
    if code == EXIT_OK {
        // Lines already read (and marked sent in positions) must not be
        // left in the channel: buffer them, then give the link one bounded
        // chance to deliver the outbox.
        while let Ok(ev) = ev_rx.try_recv() {
            if let SourceEvent::Line(line) = ev {
                ingest_line(&masker, &mut states, &outbox, line);
            }
        }
        stop_tx.send_replace(true);
        if tokio::time::timeout(STOP_FLUSH_CAP, &mut link_task)
            .await
            .is_err()
        {
            tracing::warn!("final flush to the hub did not finish within 3 s");
        }
    }
    link_task.abort();
    save_positions(&positions, &positions_path);
    code
}

/// The hub gets one list: update logs first, then the containers.
fn publish_sources(
    outbox: &Mutex<Outbox>,
    notify: &Notify,
    files: &[SourceInfo],
    docker: &[SourceInfo],
) {
    lock(outbox).set_sources([files, docker].concat());
    notify.notify_one();
}

fn save_positions(positions: &Mutex<Positions>, path: &std::path::Path) {
    if let Err(e) = lock(positions).save(path) {
        tracing::warn!(path = %path.display(), error = %e, "cannot save positions");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loghub_proto::{CollectorMsg, Level, Stream};

    fn line(source: &str, text: &str) -> LogLine {
        LogLine {
            source: source.into(),
            ts_ms: 1,
            level: Level::Info,
            stream: Stream::Stdout,
            text: text.into(),
        }
    }

    fn drained_texts(outbox: &Mutex<Outbox>) -> Vec<String> {
        lock(outbox)
            .drain(100)
            .into_iter()
            .flat_map(|m| match m {
                CollectorMsg::Logs { lines } => lines.into_iter().map(|l| l.text).collect(),
                _ => Vec::new(),
            })
            .collect()
    }

    #[test]
    fn masks_before_outbox() {
        let outbox = Mutex::new(Outbox::new(1 << 20));
        let mut states = HashMap::new();
        ingest_line(
            &Masker::builtin(),
            &mut states,
            &outbox,
            line("docker:a", "password=hunter2"),
        );
        assert_eq!(drained_texts(&outbox), vec!["password=••••••"]);
    }

    /// Raw stream bytes -> LineBuf -> sanitize -> ingest_line -> outbox texts.
    fn pipeline(raw: &[u8]) -> Vec<String> {
        let outbox = Mutex::new(Outbox::new(1 << 30));
        let mut states = HashMap::new();
        let mut buf = crate::line::LineBuf::default();
        let mut rows = Vec::new();
        for chunk in raw.chunks(4096) {
            rows.extend(buf.push(chunk));
        }
        rows.extend(buf.flush());
        for r in rows {
            let l = line("docker:a", &crate::line::sanitize(&r));
            ingest_line(&Masker::builtin(), &mut states, &outbox, l);
        }
        let mut out = Vec::new();
        while !lock(&outbox).is_empty() {
            out.extend(drained_texts(&outbox));
        }
        out
    }

    fn assert_no_part_of(secret: &str, rows: &[String]) {
        for w in 4..=secret.len() {
            for part in secret.as_bytes().windows(w) {
                let part = std::str::from_utf8(part).unwrap();
                for r in rows {
                    assert!(
                        !r.contains(part),
                        "row leaks {part:?}: ...{}",
                        &r[r.len().saturating_sub(80)..]
                    );
                }
            }
        }
    }

    #[test]
    fn secret_straddling_the_64k_cut_does_not_leak() {
        let secret = "hunter2-very-secret-tail";
        // Chunks are 4 KiB: the old cut fell on the first chunk end past 64 KiB.
        let at = crate::line::MAX_PENDING + 4096 - 20;
        let mut raw = vec![b'x'; at];
        raw.extend_from_slice(format!("password={secret} rest of line\nafter\n").as_bytes());
        let rows = pipeline(&raw);
        assert_eq!(rows.len(), 2, "one cut row plus `after`");
        assert!(rows[0].ends_with(" …[truncated]"));
        assert_eq!(rows[1], "after");
        assert_no_part_of(secret, &rows);
    }

    #[test]
    fn secret_straddling_the_16k_clamp_is_masked_before_the_cut() {
        // URL credentials need the `@`; a clamp before masking would cut it off.
        let secret = "hunter2verysecrettail";
        let mut raw = vec![b'x'; loghub_mask::MAX_LINE_BYTES - 30];
        raw.extend_from_slice(format!(" https://admin:{secret}@db.example.com/x\n").as_bytes());
        let rows = pipeline(&raw);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].ends_with(" …[truncated]"));
        assert_no_part_of(secret, &rows);
    }

    #[test]
    fn one_megabyte_line_is_exactly_one_truncated_row() {
        let mut raw = vec![b'{'; 1 << 20];
        raw.push(b'\n');
        let rows = pipeline(&raw);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].ends_with(" …[truncated]"));
        assert!(rows[0].len() <= loghub_mask::MAX_LINE_BYTES + " …[truncated]".len());
    }

    #[test]
    fn invalid_custom_rule_keeps_previous_masker() {
        let mut masker = Masker::builtin();
        let mut applied = Vec::new();
        let good = vec![MaskRuleSpec {
            id: "x".into(),
            pattern: "ZZZ[0-9]+".into(),
        }];
        update_masker(&mut masker, &mut applied, &good);
        let bad = vec![MaskRuleSpec {
            id: "bad".into(),
            pattern: "(".into(),
        }];
        update_masker(&mut masker, &mut applied, &bad);
        let outbox = Mutex::new(Outbox::new(1 << 20));
        let mut states = HashMap::new();
        ingest_line(
            &masker,
            &mut states,
            &outbox,
            line("s", "ZZZ123 password=hunter2"),
        );
        let out = drained_texts(&outbox);
        assert!(
            !out[0].contains("ZZZ123") && !out[0].contains("hunter2"),
            "{out:?}"
        );
    }
}
