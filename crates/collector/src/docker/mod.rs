//! Docker source: container discovery, log following and stats sampling over
//! the Docker Engine API (bollard).
//!
//! One session = one daemon connection: list containers (all states), follow
//! the events stream, follow logs per container (`logs`), sample stats every
//! interval (`metrics`). Any daemon failure ends the session; `run`
//! reconnects after a delay.
//!
//! Podman (Docker-compatible API) differs from Docker here; both are handled:
//! - Log timestamps carry the local UTC offset and trailing zeros
//!   (`2026-11-21T16:20:44.787294000+03:00`); Docker prints UTC `Z` and trims
//!   zeros. `line::split_docker_ts` parses any RFC 3339 offset.
//! - A destroyed container emits `remove`, not `destroy`, and there is no
//!   `stop` event (only `die`). The events filter asks for both spellings.
//! - Logs of a container with the `none` driver: Podman answers HTTP 500
//!   "... using the 'none' log driver, cannot read logs ..."; Docker answers
//!   "configured logging driver does not support reading". Both are API
//!   errors, so trying the stream decides availability on both.
//! - One-shot stats: Podman omits `memory_stats.stats` (no `inactive_file`),
//!   so used memory falls back to `usage`. `precpu_stats` is empty on both
//!   with `one-shot`, so CPU deltas use our own previous sample.
//! - Podman serves at most API 1.44; bollard defaults to 1.53, so each
//!   session negotiates the version first.
//! - With the journald events backend (rootless default), Podman delivers
//!   container events late or drops them under load. The per-tick reconcile
//!   covers state changes; a container that starts and exits again between
//!   two ticks with no event is only read again at its next start or `die`.
//!   Docker's events are reliable, so `start`/`die` trigger a re-read there.

mod image;
mod logs;
mod metrics;

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bollard::Docker;
use bollard::errors::Error as DockerError;
use bollard::models::{ContainerSummary, ContainerSummaryStateEnum};
use bollard::query_parameters::{EventsOptionsBuilder, ListContainersOptionsBuilder};
use futures_util::StreamExt;
use loghub_proto::{ContainerMetrics, LogLine, SourceInfo, SourceKind, SourceState};
use tokio::sync::{mpsc, watch};

use crate::positions::Positions;
use crate::stats::CpuSample;
use logs::{LogReport, Reports, TaskGuard};

const RECONNECT_DELAY: Duration = Duration::from_secs(5);
/// A session that ran this long counts as connected: its loss warns again
/// even when the error text repeats.
const STEADY_AFTER: Duration = Duration::from_secs(30);
/// Retry delay for a container whose logs the API refused.
const LOG_RETRY: Duration = Duration::from_secs(60);
const STACK_LABEL: &str = "com.docker.compose.project";
/// Docker names plus Podman's `remove` (Docker says `destroy`).
const WATCHED_EVENTS: [&str; 6] = ["start", "stop", "die", "destroy", "remove", "rename"];

#[derive(Debug, Clone, PartialEq)]
pub enum SourceEvent {
    /// The Docker containers (the whole list).
    Sources(Vec<SourceInfo>),
    /// The followed update log files (the whole list); see `files`.
    Files(Vec<SourceInfo>),
    Line(LogLine),
    Metrics(Vec<ContainerMetrics>),
}

pub struct DockerSource {
    docker: Docker,
}

impl DockerSource {
    /// Build a client for `docker_host` (`unix://…`, `tcp://…`, `http://…` or a
    /// bare socket path), or for `DOCKER_HOST` / the default socket. No I/O yet.
    pub fn connect(docker_host: Option<&str>) -> Result<Self, DockerError> {
        let docker = match docker_host {
            Some(h) if h.starts_with('/') => Docker::connect_with_host(&format!("unix://{h}"))?,
            Some(h) => Docker::connect_with_host(h)?,
            None => Docker::connect_with_defaults()?,
        };
        Ok(Self { docker })
    }

    /// Whether `connect` failed only because the socket file does not exist
    /// (no Docker on this host, or not started yet).
    pub fn socket_missing(e: &DockerError) -> bool {
        matches!(e, DockerError::SocketNotFoundError(_))
    }

    /// For a host without Docker: retry `connect` every `RECONNECT_DELAY`
    /// until the socket appears, then `run`. Host CPU/RAM flows meanwhile.
    pub async fn connect_later_and_run(
        tx: mpsc::Sender<SourceEvent>,
        interval: watch::Receiver<u32>,
        positions: Arc<Mutex<Positions>>,
    ) {
        let mut warned = false;
        loop {
            match Self::connect(None) {
                Ok(source) => {
                    tracing::info!("docker socket found; reading containers");
                    return source.run(tx, interval, positions).await;
                }
                Err(e) if !warned => {
                    tracing::warn!(error = %e, "no docker here; sending host CPU/RAM only until it appears");
                    warned = true;
                }
                Err(e) => tracing::debug!(error = %e, "docker still missing"),
            }
            tokio::select! {
                _ = tokio::time::sleep(RECONNECT_DELAY) => {}
                _ = tx.closed() => return,
            }
        }
    }

    /// The underlying client (used by `check`).
    pub fn client(&self) -> &Docker {
        &self.docker
    }

    /// Stream source events into `tx` until its receiver is dropped.
    /// Lines are filtered through `positions`; the caller saves them.
    pub async fn run(
        self,
        tx: mpsc::Sender<SourceEvent>,
        mut interval: watch::Receiver<u32>,
        positions: Arc<Mutex<Positions>>,
    ) {
        let mut last_error: Option<String> = None;
        loop {
            let started = Instant::now();
            match session(&self.docker, &tx, &mut interval, &positions).await {
                End::Closed => return,
                End::Lost(e) => {
                    if worth_warning(last_error.as_deref(), &e, started.elapsed()) {
                        tracing::warn!(error = %e, "docker connection lost; retrying");
                    } else {
                        tracing::debug!(error = %e, "docker still unreachable; retrying");
                    }
                    last_error = Some(e);
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(RECONNECT_DELAY) => {}
                _ = tx.closed() => return,
            }
        }
    }
}

/// Why a session stopped.
enum End {
    /// The event receiver is gone: stop for good.
    Closed,
    /// The daemon failed: reconnect.
    Lost(String),
}

fn lost(e: DockerError) -> End {
    End::Lost(e.to_string())
}

/// Whether a lost session warns: a new error, or one after a session that
/// ran a while. A host without Docker fails every `RECONNECT_DELAY` with the
/// same error; those repeats only go to debug.
fn worth_warning(last_error: Option<&str>, error: &str, ran: Duration) -> bool {
    ran >= STEADY_AFTER || last_error != Some(error)
}

struct Tracked {
    id: String,
    info: SourceInfo,
    logs: Option<TaskGuard>,
    /// Logs were read at least once for this container id.
    attached: bool,
    /// When the API last refused this container's logs.
    failed_at: Option<Instant>,
    /// Started or died since the last follower began. Kept until a follower
    /// attaches, as the previous one may still be draining when the event is
    /// handled. The read after `die` catches lines a follower attached too
    /// early (or ended too soon) missed; positions drop the overlap.
    reread_pending: bool,
}

impl Tracked {
    fn new(id: String, info: SourceInfo) -> Self {
        Tracked {
            id,
            info,
            logs: None,
            attached: false,
            failed_at: None,
            reread_pending: false,
        }
    }

    /// Whether to start a log follower now. Readable logs are read once in
    /// any state (catch up history), after every start or stop (`reread`)
    /// even if the container already exited again, and whenever it runs
    /// without a reader. Refused logs are retried on `reread` or after
    /// `LOG_RETRY`.
    fn should_attach(&self, reread: bool, now: Instant) -> bool {
        if self.logs.is_some() {
            return false;
        }
        if !self.info.logs_available {
            let due = self
                .failed_at
                .is_none_or(|at| now.saturating_duration_since(at) >= LOG_RETRY);
            return reread || due;
        }
        !self.attached || reread || self.info.state == SourceState::Running
    }
}

struct Session {
    docker: Docker,
    tx: mpsc::Sender<SourceEvent>,
    positions: Arc<Mutex<Positions>>,
    reports: Reports,
    containers: HashMap<String, Tracked>,
    /// Version label per image id.
    versions: image::Versions,
    /// Previous CPU sample per container id.
    prev_cpu: HashMap<String, CpuSample>,
    sent: Option<Vec<SourceInfo>>,
    /// Container ids with a `start` or `die` event since the last reconcile.
    lifecycle: HashSet<String>,
}

async fn session(
    docker: &Docker,
    tx: &mpsc::Sender<SourceEvent>,
    interval: &mut watch::Receiver<u32>,
    positions: &Arc<Mutex<Positions>>,
) -> End {
    let docker = match docker.clone().negotiate_version().await {
        Ok(d) => d,
        Err(e) => return lost(e),
    };
    let (reports, mut report_rx) = mpsc::unbounded_channel();
    let mut s = Session {
        docker,
        tx: tx.clone(),
        positions: positions.clone(),
        reports,
        containers: HashMap::new(),
        versions: image::Versions::default(),
        prev_cpu: HashMap::new(),
        lifecycle: HashSet::new(),
        sent: None,
    };
    let Err(end) = s.drive(&mut report_rx, interval).await;
    end
}

impl Session {
    async fn drive(
        &mut self,
        reports: &mut mpsc::UnboundedReceiver<(String, String, LogReport)>,
        interval: &mut watch::Receiver<u32>,
    ) -> Result<Infallible, End> {
        let filters = HashMap::from([
            ("type", vec!["container"]),
            ("event", WATCHED_EVENTS.to_vec()),
        ]);
        let opts = EventsOptionsBuilder::default().filters(&filters).build();
        let mut events = Box::pin(self.docker.events(Some(opts)));
        // Ticks also reconcile, which covers events missed while subscribing.
        let mut ticker = crate::ticker(*interval.borrow_and_update());
        let mut interval_open = true;
        loop {
            tokio::select! {
                ev = events.next() => match ev {
                    Some(Ok(ev)) => {
                        // A short-lived container may have exited again before
                        // the list call, so remember that it started or died.
                        if matches!(ev.action.as_deref(), Some("start" | "die"))
                            && let Some(id) = ev.actor.and_then(|a| a.id)
                        {
                            self.lifecycle.insert(id);
                        }
                        self.reconcile().await?
                    }
                    Some(Err(e)) => return Err(lost(e)),
                    None => return Err(End::Lost("event stream closed".into())),
                },
                Some((key, id, report)) = reports.recv() => self.on_report(&key, &id, report).await?,
                _ = ticker.tick() => {
                    self.reconcile().await?;
                    self.sample_stats().await?;
                }
                changed = interval.changed(), if interval_open => match changed {
                    Ok(()) => ticker = crate::ticker(*interval.borrow_and_update()),
                    Err(_) => interval_open = false,
                },
                _ = self.tx.closed() => return Err(End::Closed),
            }
        }
    }

    /// Sync tracked containers with the daemon's list, start log readers,
    /// and send `Sources` if anything changed.
    async fn reconcile(&mut self) -> Result<(), End> {
        let opts = ListContainersOptionsBuilder::default().all(true).build();
        let list = self
            .docker
            .list_containers(Some(opts))
            .await
            .map_err(lost)?;
        let mut seen = HashSet::new();
        for (id, mut info) in list.iter().filter_map(summary_info) {
            seen.insert(info.key.clone());
            if let Some(image) = &mut info.image {
                let docker = &self.docker;
                let image_id = image.id.clone();
                image.version = self
                    .versions
                    .get(&image.id, || async move {
                        docker.inspect_image(&image_id).await
                    })
                    .await;
            }
            let t = self
                .containers
                .entry(info.key.clone())
                .or_insert_with(|| Tracked::new(id.clone(), info.clone()));
            if t.id != id {
                // Recreated under the same name: same key, new container.
                *t = Tracked::new(id, info.clone());
            }
            if self.lifecycle.contains(&t.id)
                || (info.state == SourceState::Running && t.info.state != SourceState::Running)
            {
                t.reread_pending = true;
            }
            t.info.name = info.name;
            t.info.stack = info.stack;
            t.info.state = info.state;
            t.info.image = info.image;
            if t.should_attach(t.reread_pending, Instant::now()) {
                t.logs = Some(logs::spawn(
                    &self.docker,
                    &t.id,
                    &t.info.key,
                    &self.tx,
                    &self.positions,
                    &self.reports,
                ));
                t.attached = true;
                t.reread_pending = false;
            }
        }
        self.lifecycle.clear();
        self.containers.retain(|key, _| seen.contains(key));
        let ids: HashSet<&String> = self.containers.values().map(|t| &t.id).collect();
        self.prev_cpu.retain(|id, _| ids.contains(id));
        let images: HashSet<&str> = self
            .containers
            .values()
            .filter_map(|t| Some(t.info.image.as_ref()?.id.as_str()))
            .collect();
        self.versions.retain(&images);
        self.send_sources().await
    }

    async fn on_report(&mut self, key: &str, id: &str, report: LogReport) -> Result<(), End> {
        let Some(t) = self.containers.get_mut(key).filter(|t| t.id == id) else {
            return Ok(()); // from a container that is gone or was replaced
        };
        match report {
            LogReport::Alive => {
                t.info.logs_available = true;
                t.info.unavailable_reason = None;
                t.failed_at = None;
            }
            LogReport::Ended => t.logs = None,
            LogReport::Failed(err) => {
                t.logs = None;
                let driver = logs::driver(&self.docker, id).await;
                if t.info.logs_available {
                    tracing::warn!(source = key, driver, error = %err, "container logs unavailable");
                } else {
                    tracing::debug!(source = key, driver, error = %err, "container logs still unavailable");
                }
                t.info.logs_available = false;
                t.info.unavailable_reason = Some(format!("{driver}: {err}"));
                t.failed_at = Some(Instant::now());
            }
        }
        self.send_sources().await
    }

    async fn send_sources(&mut self) -> Result<(), End> {
        let mut list: Vec<SourceInfo> = self.containers.values().map(|t| t.info.clone()).collect();
        list.sort_by(|a, b| a.key.cmp(&b.key));
        if self.sent.as_ref() == Some(&list) {
            return Ok(());
        }
        self.sent = Some(list.clone());
        self.tx
            .send(SourceEvent::Sources(list))
            .await
            .map_err(|_| End::Closed)
    }

    async fn sample_stats(&mut self) -> Result<(), End> {
        let running: Vec<(String, String)> = self
            .containers
            .values()
            .filter(|t| t.info.state == SourceState::Running)
            .map(|t| (t.info.key.clone(), t.id.clone()))
            .collect();
        let metrics = metrics::sample(&self.docker, running, &mut self.prev_cpu).await;
        if metrics.is_empty() {
            return Ok(());
        }
        self.tx
            .send(SourceEvent::Metrics(metrics))
            .await
            .map_err(|_| End::Closed)
    }
}

/// Compose renames the old container aside to `<12 hex>_<name>` while it
/// recreates a service. Such a container is not a source of its own.
fn is_compose_aside(name: &str, labels: Option<&HashMap<String, String>>) -> bool {
    let b = name.as_bytes();
    b.len() > 12
        && b[12] == b'_'
        && b[..12]
            .iter()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        && labels.is_some_and(|l| l.contains_key(STACK_LABEL))
}

/// Container id and source info from a list entry; `None` without id or name.
fn summary_info(c: &ContainerSummary) -> Option<(String, SourceInfo)> {
    let id = c.id.clone()?;
    // Legacy links add aliases like `/other/alias`; the real name has one `/`.
    let names = c.names.as_deref()?;
    let name = names
        .iter()
        .map(|n| n.trim_start_matches('/'))
        .find(|n| !n.contains('/'))
        .or_else(|| names.first().map(|n| n.trim_start_matches('/')))?;
    if is_compose_aside(name, c.labels.as_ref()) {
        return None;
    }
    let state = match c.state {
        Some(ContainerSummaryStateEnum::RUNNING) => SourceState::Running,
        Some(ContainerSummaryStateEnum::EXITED | ContainerSummaryStateEnum::DEAD) => {
            SourceState::Exited
        }
        Some(ContainerSummaryStateEnum::RESTARTING) => SourceState::Restarting,
        Some(ContainerSummaryStateEnum::PAUSED) => SourceState::Paused,
        Some(ContainerSummaryStateEnum::CREATED) => SourceState::Created,
        _ => SourceState::Unknown,
    };
    let info = SourceInfo {
        key: format!("docker:{name}"),
        name: name.to_owned(),
        kind: SourceKind::Container,
        stack: c.labels.as_ref().and_then(|l| l.get(STACK_LABEL)).cloned(),
        logs_available: true,
        unavailable_reason: None,
        state,
        image: image::summary_image(c),
    };
    Some((id, info))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(state: SourceState, logs_available: bool) -> SourceInfo {
        SourceInfo {
            key: "docker:x".into(),
            name: "x".into(),
            kind: SourceKind::Container,
            stack: None,
            logs_available,
            unavailable_reason: None,
            state,
            image: None,
        }
    }

    #[test]
    fn repeated_docker_error_warns_once() {
        let quick = Duration::from_millis(5);
        assert!(worth_warning(None, "no socket", quick));
        assert!(!worth_warning(Some("no socket"), "no socket", quick));
        assert!(worth_warning(Some("no socket"), "refused", quick));
        // Connected for a while, then lost with the old text: warn again.
        assert!(worth_warning(Some("no socket"), "no socket", STEADY_AFTER));
    }

    #[test]
    fn failed_logs_retried_after_a_minute() {
        let now = Instant::now();
        let mut t = Tracked::new("id".into(), info(SourceState::Running, false));
        t.attached = true;
        t.failed_at = Some(now);
        assert!(!t.should_attach(false, now + Duration::from_secs(10)));
        assert!(t.should_attach(false, now + LOG_RETRY));
        assert!(t.should_attach(true, now), "restart retries at once");
        t.info.state = SourceState::Exited;
        assert!(
            t.should_attach(false, now + LOG_RETRY),
            "retried in any state"
        );
    }

    #[test]
    fn readable_logs_attach_once_then_while_running() {
        let now = Instant::now();
        let mut t = Tracked::new("id".into(), info(SourceState::Exited, true));
        assert!(t.should_attach(false, now));
        t.attached = true;
        assert!(!t.should_attach(false, now));
        // Started and already exited again before we listed it.
        assert!(t.should_attach(true, now), "short restart is read");
        t.info.state = SourceState::Running;
        assert!(t.should_attach(false, now));
    }

    #[test]
    fn compose_aside_names_ignored_only_with_compose_label() {
        let compose = HashMap::from([(STACK_LABEL.to_string(), "app".to_string())]);
        assert!(is_compose_aside("0123456789ab_web", Some(&compose)));
        assert!(!is_compose_aside("0123456789ab_web", None));
        assert!(!is_compose_aside("0123456789AB_web", Some(&compose)));
        assert!(!is_compose_aside("0123456789a_web", Some(&compose)));
        assert!(!is_compose_aside("web", Some(&compose)));
        let c = ContainerSummary {
            id: Some("i".into()),
            names: Some(vec!["/0123456789ab_web".into()]),
            labels: Some(compose),
            ..Default::default()
        };
        assert!(summary_info(&c).is_none());
    }
}
