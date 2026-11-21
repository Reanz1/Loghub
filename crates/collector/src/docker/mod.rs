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

mod logs;
mod metrics;

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bollard::Docker;
use bollard::errors::Error as DockerError;
use bollard::models::{ContainerSummary, ContainerSummaryStateEnum};
use bollard::query_parameters::{EventsOptionsBuilder, ListContainersOptionsBuilder};
use futures_util::StreamExt;
use loghub_proto::{ContainerMetrics, LogLine, SourceInfo, SourceKind, SourceState};
use tokio::sync::{mpsc, watch};
use tokio::time::{Interval, MissedTickBehavior};

use crate::positions::Positions;
use crate::stats::CpuSample;
use logs::{LogReport, Reports, TaskGuard};

const RECONNECT_DELAY: Duration = Duration::from_secs(5);
const STACK_LABEL: &str = "com.docker.compose.project";
/// Docker names plus Podman's `remove` (Docker says `destroy`).
const WATCHED_EVENTS: [&str; 6] = ["start", "stop", "die", "destroy", "remove", "rename"];

#[derive(Debug, Clone, PartialEq)]
pub enum SourceEvent {
    Sources(Vec<SourceInfo>),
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

    /// Stream source events into `tx` until its receiver is dropped.
    /// Lines are filtered through `positions`; the caller saves them.
    pub async fn run(
        self,
        tx: mpsc::Sender<SourceEvent>,
        mut interval: watch::Receiver<u32>,
        positions: Arc<Mutex<Positions>>,
    ) {
        loop {
            match session(&self.docker, &tx, &mut interval, &positions).await {
                End::Closed => return,
                End::Lost(e) => tracing::warn!(error = %e, "docker connection lost; retrying"),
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

struct Tracked {
    id: String,
    info: SourceInfo,
    logs: Option<TaskGuard>,
    /// Logs were read at least once for this container id.
    attached: bool,
}

struct Session {
    docker: Docker,
    tx: mpsc::Sender<SourceEvent>,
    positions: Arc<Mutex<Positions>>,
    reports: Reports,
    containers: HashMap<String, Tracked>,
    /// Previous CPU sample per container id.
    prev_cpu: HashMap<String, CpuSample>,
    sent: Option<Vec<SourceInfo>>,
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
        prev_cpu: HashMap::new(),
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
        let mut ticker = new_ticker(*interval.borrow_and_update());
        let mut interval_open = true;
        loop {
            tokio::select! {
                ev = events.next() => match ev {
                    Some(Ok(_)) => self.reconcile().await?,
                    Some(Err(e)) => return Err(lost(e)),
                    None => return Err(End::Lost("event stream closed".into())),
                },
                Some((key, id, report)) = reports.recv() => self.on_report(&key, &id, report).await?,
                _ = ticker.tick() => {
                    self.reconcile().await?;
                    self.sample_stats().await?;
                }
                changed = interval.changed(), if interval_open => match changed {
                    Ok(()) => ticker = new_ticker(*interval.borrow_and_update()),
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
        for (id, info) in list.iter().filter_map(summary_info) {
            seen.insert(info.key.clone());
            let t = self
                .containers
                .entry(info.key.clone())
                .or_insert_with(|| Tracked {
                    id: id.clone(),
                    info: info.clone(),
                    logs: None,
                    attached: false,
                });
            if t.id != id {
                // Recreated under the same name: same key, new container.
                *t = Tracked {
                    id,
                    info: info.clone(),
                    logs: None,
                    attached: false,
                };
            }
            let running = info.state == SourceState::Running;
            let restarted = running && t.info.state != SourceState::Running;
            t.info.name = info.name;
            t.info.stack = info.stack;
            t.info.state = info.state;
            // Read once in any state (catch up history); re-attach whenever it
            // runs again. Unreadable logs are retried only after a restart.
            if t.logs.is_none() && (!t.attached || running) && (t.info.logs_available || restarted)
            {
                t.logs = Some(logs::spawn(
                    &self.docker,
                    &t.id,
                    &t.info.key,
                    &self.tx,
                    &self.positions,
                    &self.reports,
                ));
                t.attached = true;
            }
        }
        self.containers.retain(|key, _| seen.contains(key));
        let ids: HashSet<&String> = self.containers.values().map(|t| &t.id).collect();
        self.prev_cpu.retain(|id, _| ids.contains(id));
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
            }
            LogReport::Ended => t.logs = None,
            LogReport::Failed(err) => {
                t.logs = None;
                let driver = logs::driver(&self.docker, id).await;
                tracing::warn!(source = key, driver, error = %err, "container logs unavailable");
                t.info.logs_available = false;
                t.info.unavailable_reason = Some(format!("{driver}: {err}"));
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

fn new_ticker(secs: u32) -> Interval {
    let mut t = tokio::time::interval(Duration::from_secs(secs.max(1).into()));
    t.set_missed_tick_behavior(MissedTickBehavior::Delay);
    t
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
    };
    Some((id, info))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
