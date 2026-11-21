//! `run`: wires sources, masking, outbox and the hub link together.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use loghub_mask::{BlockState, Masker};
use loghub_proto::{CollectorConfig, ContainerMetrics, LogLine, MaskRuleSpec};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::backoff::Backoff;
use crate::config::Config;
use crate::docker::{DockerSource, SourceEvent};
use crate::host::{HostSampler, hostname};
use crate::link::{self, LinkConfig, LinkError};
use crate::outbox::Outbox;
use crate::positions::Positions;

/// Offline buffer: 50 MiB of log text.
pub const OUTBOX_BYTES: usize = 52_428_800;
const POSITIONS_SAVE_EVERY: Duration = Duration::from_secs(5);
const STABLE_AFTER: Duration = Duration::from_secs(30);

pub const EXIT_OK: u8 = 0;
pub const EXIT_FAILURE: u8 = 1;
pub const EXIT_CONFIG: u8 = 2;
pub const EXIT_REJECTED: u8 = 3;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Masks `line.text` (state per source key), then buffers it. Nothing reaches
/// the outbox unmasked.
pub fn ingest_line(
    masker: &Masker,
    states: &mut HashMap<String, BlockState>,
    outbox: &Mutex<Outbox>,
    mut line: LogLine,
) {
    let state = states.entry(line.source.clone()).or_default();
    let masked = masker.mask(state, &line.text).into_owned();
    line.text = masked;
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

/// Link loop with backoff. Returns the reason when the hub rejects us.
async fn link_loop(
    cfg: LinkConfig,
    outbox: Arc<Mutex<Outbox>>,
    notify: Arc<Notify>,
    config_tx: watch::Sender<CollectorConfig>,
) -> String {
    let mut backoff = Backoff::new();
    loop {
        let started = Instant::now();
        match link::run(&cfg, outbox.clone(), notify.clone(), config_tx.clone()).await {
            Ok(()) => tracing::info!("hub closed the connection"),
            Err(LinkError::Rejected(m)) => return m,
            Err(LinkError::Transport(m)) => tracing::warn!(error = %m, "hub link failed"),
        }
        if started.elapsed() >= STABLE_AFTER {
            backoff.reset();
        }
        tokio::time::sleep(backoff.next_delay()).await;
    }
}

fn sample_ticker(secs: u32) -> tokio::time::Interval {
    let mut t = tokio::time::interval(Duration::from_secs(u64::from(secs.max(1))));
    t.set_missed_tick_behavior(MissedTickBehavior::Delay);
    t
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

/// Runs until SIGTERM / Ctrl-C (exit 0) or a hub rejection (exit 3).
pub async fn run(cfg: Config) -> u8 {
    if let Err(e) = std::fs::create_dir_all(&cfg.state_dir) {
        tracing::error!(dir = %cfg.state_dir.display(), error = %e, "cannot create state_dir");
        return EXIT_FAILURE;
    }
    let source = match DockerSource::connect(cfg.docker_host.as_deref()) {
        Ok(s) => s,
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

    let docker_task = tokio::spawn(source.run(ev_tx, interval_rx, positions.clone()));
    let link_cfg = LinkConfig {
        hub_url: cfg.hub_url.clone(),
        token: cfg.token.clone(),
        pin: cfg.fingerprint,
        hostname: hostname(),
    };
    let mut link_task = tokio::spawn(link_loop(
        link_cfg,
        outbox.clone(),
        notify.clone(),
        config_tx,
    ));

    let mut masker = Masker::builtin();
    let mut applied_rules: Vec<MaskRuleSpec> = Vec::new();
    let mut states: HashMap<String, BlockState> = HashMap::new();
    let mut sampler = HostSampler::new();
    let mut containers: Vec<ContainerMetrics> = Vec::new();
    let mut sample_tick = sample_ticker(CollectorConfig::default().sample_interval_s);
    let mut save_tick = tokio::time::interval(POSITIONS_SAVE_EVERY);
    save_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut config_open = true;
    let stop = shutdown_signal();
    tokio::pin!(stop);
    tracing::info!(hub = %cfg.hub_url, "collector started");

    let code = loop {
        tokio::select! {
            _ = &mut stop => {
                tracing::info!("stop signal received");
                break EXIT_OK;
            }
            res = &mut link_task => {
                match res {
                    Ok(reason) => tracing::error!(reason = %reason, "hub rejected this collector"),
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
                    lock(&outbox).set_sources(s);
                    notify.notify_one();
                }
                Some(SourceEvent::Metrics(m)) => containers = m,
                None => {
                    tracing::error!("docker source stopped");
                    break EXIT_FAILURE;
                }
            },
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
                    sample_tick = sample_ticker(secs);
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
    link_task.abort();
    save_positions(&positions, &positions_path);
    code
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
