//! Live tests against a real Docker-compatible daemon.
//!
//! Skipped unless `LOGHUB_TEST_DOCKER=1`. The daemon comes from `DOCKER_HOST`
//! (in dev: the rootless Podman socket). Every test container is named
//! `loghub-test-<unique>` and removed at the end, even when the test fails.

use std::future::Future;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bollard::Docker;
use bollard::models::{ContainerCreateBody, HostConfig, HostConfigLogConfig};
use bollard::query_parameters::{
    CreateContainerOptionsBuilder, CreateImageOptionsBuilder, RemoveContainerOptionsBuilder,
};
use futures_util::StreamExt;
use loghub_collector::docker::{DockerSource, SourceEvent};
use loghub_collector::positions::Positions;
use loghub_proto::{Level, LogLine, SourceInfo, SourceState};
use tokio::sync::{mpsc, watch};

const IMAGE: &str = "docker.io/library/alpine:3";
const WAIT: Duration = Duration::from_secs(30);

fn enabled() -> bool {
    std::env::var("LOGHUB_TEST_DOCKER").as_deref() == Ok("1")
}

fn unique_name() -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    format!(
        "loghub-test-{}-{nanos:x}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

fn docker() -> Docker {
    Docker::connect_with_defaults().expect("DOCKER_HOST usable")
}

async fn ensure_image(d: &Docker) {
    if d.inspect_image(IMAGE).await.is_ok() {
        return;
    }
    let opts = CreateImageOptionsBuilder::default()
        .from_image("docker.io/library/alpine")
        .tag("3")
        .build();
    let mut pull = d.create_image(Some(opts), None, None);
    while let Some(r) = pull.next().await {
        r.expect("pull alpine");
    }
}

async fn run_container(d: &Docker, name: &str, body: ContainerCreateBody) {
    let opts = CreateContainerOptionsBuilder::default().name(name).build();
    let body = ContainerCreateBody {
        image: Some(IMAGE.into()),
        ..body
    };
    d.create_container(Some(opts), body).await.expect("create");
    d.start_container(name, None).await.expect("start");
}

fn sh(script: &str) -> ContainerCreateBody {
    ContainerCreateBody {
        cmd: Some(vec!["sh".into(), "-c".into(), script.into()]),
        ..Default::default()
    }
}

async fn remove(d: &Docker, name: &str) {
    // Kill first: `sh` as PID 1 ignores SIGTERM, so a plain forced remove
    // would wait out the stop timeout.
    let _ = d.kill_container(name, None).await;
    let opts = RemoveContainerOptionsBuilder::default().force(true).build();
    let _ = d.remove_container(name, Some(opts)).await;
}

/// Run `body` with the given container names, then force-remove them even if
/// `body` panicked.
async fn with_containers<F, Fut>(names: Vec<String>, body: F)
where
    F: FnOnce(Vec<String>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let d = docker();
    ensure_image(&d).await;
    let res = tokio::spawn(body(names.clone())).await;
    for n in &names {
        remove(&d, n).await;
    }
    if let Err(e) = res {
        std::panic::resume_unwind(e.into_panic());
    }
}

struct Running {
    rx: mpsc::Receiver<SourceEvent>,
    task: tokio::task::JoinHandle<()>,
    _interval: watch::Sender<u32>,
    /// Latest `Sources` seen, including ones skipped while waiting for lines.
    sources: Vec<SourceInfo>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn start_source() -> Running {
    let src = DockerSource::connect(None).expect("connect");
    let (tx, rx) = mpsc::channel(1024);
    let (itx, irx) = watch::channel(1);
    let positions = Arc::new(Mutex::new(Positions::default()));
    let task = tokio::spawn(src.run(tx, irx, positions));
    Running {
        rx,
        task,
        _interval: itx,
        sources: Vec::new(),
    }
}

impl Running {
    /// Next event matching `f`, or panic after `WAIT`.
    async fn wait_for<T>(&mut self, what: &str, mut f: impl FnMut(&SourceEvent) -> Option<T>) -> T {
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(left, self.rx.recv()).await {
                Ok(Some(ev)) => {
                    if let SourceEvent::Sources(s) = &ev {
                        self.sources = s.clone();
                    }
                    if let Some(v) = f(&ev) {
                        return v;
                    }
                }
                Ok(None) => panic!("source stopped while waiting for {what}"),
                Err(_) => panic!("timed out waiting for {what}"),
            }
        }
    }

    async fn line(&mut self, key: &str) -> LogLine {
        self.wait_for(&format!("line from {key}"), |ev| match ev {
            SourceEvent::Line(l) if l.source == key => Some(l.clone()),
            _ => None,
        })
        .await
    }

    async fn source(
        &mut self,
        key: &str,
        mut f: impl FnMut(&SourceInfo) -> bool,
    ) -> Vec<SourceInfo> {
        if self.sources.iter().any(|i| i.key == key && f(i)) {
            return self.sources.clone();
        }
        self.wait_for(&format!("sources with {key}"), |ev| match ev {
            SourceEvent::Sources(s) if s.iter().any(|i| i.key == key && f(i)) => Some(s.clone()),
            _ => None,
        })
        .await
    }
}

macro_rules! live {
    () => {
        if !enabled() {
            eprintln!("skipped: set LOGHUB_TEST_DOCKER=1");
            return;
        }
    };
}

#[tokio::test(flavor = "multi_thread")]
async fn logs_and_levels_from_real_container() {
    live!();
    with_containers(vec![unique_name()], |names| async move {
        let d = docker();
        let name = &names[0];
        let key = format!("docker:{name}");
        let mut src = start_source();
        run_container(&d, name, sh("echo 'ERROR boom'; echo 'INFO ok'; sleep 60")).await;
        let a = src.line(&key).await;
        let b = src.line(&key).await;
        assert_eq!((a.text.as_str(), a.level), ("ERROR boom", Level::Error));
        assert_eq!((b.text.as_str(), b.level), ("INFO ok", Level::Info));
        assert!(a.ts_ms > 1_700_000_000_000 && a.ts_ms <= b.ts_ms);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn recreated_container_keeps_key() {
    live!();
    with_containers(vec![unique_name()], |names| async move {
        let d = docker();
        let name = &names[0];
        let key = format!("docker:{name}");
        let mut src = start_source();
        run_container(&d, name, sh("echo first; sleep 60")).await;
        assert_eq!(src.line(&key).await.text, "first");

        remove(&d, name).await;
        run_container(&d, name, sh("echo second; sleep 60")).await;
        // `first` must not be replayed: the next line under this key is `second`.
        assert_eq!(src.line(&key).await.text, "second");

        let sources = src.source(&key, |i| i.logs_available).await;
        assert_eq!(sources.iter().filter(|i| i.key == key).count(), 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tty_container_logs_arrive() {
    live!();
    with_containers(vec![unique_name()], |names| async move {
        let d = docker();
        let name = &names[0];
        let key = format!("docker:{name}");
        let mut src = start_source();
        let body = ContainerCreateBody {
            tty: Some(true),
            ..sh("echo 'WARN tty line'; sleep 60")
        };
        run_container(&d, name, body).await;
        let l = src.line(&key).await;
        assert_eq!((l.text.as_str(), l.level), ("WARN tty line", Level::Warn));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_log_driver_marks_unavailable() {
    live!();
    with_containers(vec![unique_name()], |names| async move {
        let d = docker();
        let name = &names[0];
        let key = format!("docker:{name}");
        let mut src = start_source();
        let body = ContainerCreateBody {
            host_config: Some(HostConfig {
                log_config: Some(HostConfigLogConfig {
                    typ: Some("none".into()),
                    config: None,
                }),
                ..Default::default()
            }),
            ..sh("echo hidden; sleep 60")
        };
        run_container(&d, name, body).await;
        let sources = src.source(&key, |i| !i.logs_available).await;
        let info = sources.iter().find(|i| i.key == key).unwrap();
        let reason = info.unavailable_reason.as_deref().unwrap_or_default();
        assert!(reason.starts_with("none: "), "{reason}");
        eprintln!("unavailable_reason: {reason}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stats_in_range() {
    live!();
    with_containers(vec![unique_name()], |names| async move {
        let d = docker();
        let name = &names[0];
        let key = format!("docker:{name}");
        let mut src = start_source();
        run_container(&d, name, sh("while :; do :; done")).await;
        let m = src
            .wait_for("metrics", |ev| match ev {
                SourceEvent::Metrics(ms) => ms.iter().find(|m| m.source == key).cloned(),
                _ => None,
            })
            .await;
        assert!((0.0..=100.0).contains(&m.cpu_pct), "cpu {}", m.cpu_pct);
        assert!((0.0..=100.0).contains(&m.mem_pct), "mem {}", m.mem_pct);
        assert!(m.cpu_docker_pct >= m.cpu_pct);
        assert!(m.mem_limit_bytes > 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stopped_container_stays_listed_as_exited() {
    live!();
    with_containers(vec![unique_name()], |names| async move {
        let d = docker();
        let name = &names[0];
        let key = format!("docker:{name}");
        let mut src = start_source();
        run_container(&d, name, sh("echo bye")).await;
        assert_eq!(src.line(&key).await.text, "bye");
        src.source(&key, |i| i.state == SourceState::Exited).await;
    })
    .await;
}
