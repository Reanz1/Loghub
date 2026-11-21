//! One task per container that follows its log stream and emits lines.

use std::sync::{Arc, Mutex};

use bollard::Docker;
use bollard::container::LogOutput;
use bollard::errors::Error as DockerError;
use bollard::query_parameters::{LogsOptions, LogsOptionsBuilder};
use futures_util::StreamExt;
use loghub_proto::{LogLine, Stream};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use super::{SourceEvent, now_ms};
use crate::level;
use crate::line::{LineBuf, sanitize, split_docker_ts};
use crate::positions::Positions;

/// Lines of history read for a container without a saved position.
const INITIAL_TAIL: &str = "500";

/// Report from a log task to its session.
pub(super) enum LogReport {
    /// The stream produced output, so logs are readable.
    Alive,
    /// The stream ended (container stopped, or a transport error).
    Ended,
    /// The API refused the stream; the daemon's error message.
    Failed(String),
}

/// Reports tagged with `(source key, container id)`.
pub(super) type Reports = mpsc::UnboundedSender<(String, String, LogReport)>;

/// Aborts the task when dropped (container removed, replaced or session over).
pub(super) struct TaskGuard(AbortHandle);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Start following the logs of container `id`, resuming from `positions`.
pub(super) fn spawn(
    docker: &Docker,
    id: &str,
    key: &str,
    tx: &mpsc::Sender<SourceEvent>,
    positions: &Arc<Mutex<Positions>>,
    reports: &Reports,
) -> TaskGuard {
    let builder = LogsOptionsBuilder::default()
        .follow(true)
        .stdout(true)
        .stderr(true)
        .timestamps(true);
    let last = {
        let mut p = lock(positions);
        // The new follower replays from `since`; match it against the mark.
        p.begin_replay(key);
        p.last_ts(key)
    };
    // `since` is whole seconds and inclusive; positions drop the overlap.
    let opts = match last {
        Some(ns) => builder
            .since(i32::try_from(ns.div_euclid(1_000_000_000)).unwrap_or(i32::MAX))
            .tail("all"),
        None => builder.tail(INITIAL_TAIL),
    }
    .build();
    let reader = LogReader {
        key: key.to_owned(),
        tx: tx.clone(),
        positions: positions.clone(),
    };
    let task = tokio::spawn(reader.follow(docker.clone(), id.to_owned(), opts, reports.clone()));
    TaskGuard(task.abort_handle())
}

/// The container's configured log driver, for the unavailable reason.
pub(super) async fn driver(docker: &Docker, id: &str) -> String {
    docker
        .inspect_container(id, None)
        .await
        .ok()
        .and_then(|i| i.host_config?.log_config?.typ)
        .unwrap_or_else(|| "unknown".into())
}

fn lock(p: &Mutex<Positions>) -> std::sync::MutexGuard<'_, Positions> {
    p.lock().unwrap_or_else(|e| e.into_inner())
}

struct LogReader {
    key: String,
    tx: mpsc::Sender<SourceEvent>,
    positions: Arc<Mutex<Positions>>,
}

impl LogReader {
    async fn follow(self, docker: Docker, id: String, opts: LogsOptions, reports: Reports) {
        let report = |r| {
            let _ = reports.send((self.key.clone(), id.clone(), r));
        };
        let mut stream = docker.logs(&id, Some(opts));
        let (mut out, mut err) = (LineBuf::default(), LineBuf::default());
        let mut alive = false;
        let end = loop {
            let chunk = match stream.next().await {
                None => {
                    // A clean end with no output still proves logs are readable.
                    if !alive {
                        report(LogReport::Alive);
                    }
                    break LogReport::Ended;
                }
                Some(Err(DockerError::DockerResponseServerError { message, .. })) if !alive => {
                    break LogReport::Failed(message);
                }
                Some(Err(e)) => {
                    tracing::debug!(source = self.key, error = %e, "log stream ended");
                    break LogReport::Ended;
                }
                Some(Ok(chunk)) => chunk,
            };
            if !alive {
                alive = true;
                report(LogReport::Alive);
            }
            let (buf, stream, bytes) = match chunk {
                LogOutput::StdOut { message } | LogOutput::Console { message } => {
                    (&mut out, Stream::Stdout, message)
                }
                LogOutput::StdErr { message } => (&mut err, Stream::Stderr, message),
                LogOutput::StdIn { .. } => continue,
            };
            for raw in buf.push(&bytes) {
                if !self.emit(stream, &raw).await {
                    return;
                }
            }
        };
        for (buf, stream) in [(&mut out, Stream::Stdout), (&mut err, Stream::Stderr)] {
            if let Some(raw) = buf.flush()
                && !self.emit(stream, &raw).await
            {
                return;
            }
        }
        report(end);
    }

    /// Send one line unless positions say it was already sent.
    /// Returns `false` once the receiver is gone.
    async fn emit(&self, stream: Stream, raw: &[u8]) -> bool {
        let text = sanitize(raw);
        let (ts_ns, msg) = match split_docker_ts(&text) {
            Some((ts_ns, msg)) => {
                if !lock(&self.positions).is_new(&self.key, ts_ns) {
                    return true;
                }
                (Some(ts_ns), msg)
            }
            None => (None, text.as_str()),
        };
        let line = LogLine {
            source: self.key.clone(),
            ts_ms: ts_ns.map_or_else(now_ms, |ns| ns.div_euclid(1_000_000)),
            level: level::detect(msg),
            stream,
            text: msg.to_owned(),
        };
        if self.tx.send(SourceEvent::Line(line)).await.is_err() {
            return false;
        }
        // Only a line that was really sent counts as sent.
        if let Some(ns) = ts_ns {
            lock(&self.positions).mark_sent(&self.key, ns);
        }
        true
    }
}
