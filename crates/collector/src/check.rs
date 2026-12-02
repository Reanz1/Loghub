//! `check`: config, Docker and hub diagnostics.

use std::time::Duration;

use bollard::query_parameters::{ListContainersOptionsBuilder, LogsOptionsBuilder};
use futures_util::StreamExt;
use serde::Serialize;

use crate::config::Config;
use crate::docker::DockerSource;
use crate::link::{self, LinkError};

const STEP_TIMEOUT: Duration = Duration::from_secs(15);
const LOG_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    /// Worth knowing, does not fail the check (for example a container whose
    /// log driver cannot be read).
    Warn,
    Fail,
}

#[derive(Debug, Serialize)]
pub struct Item {
    pub name: String,
    pub status: Status,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub ok: bool,
    pub checks: Vec<Item>,
}

impl Report {
    fn new(checks: Vec<Item>) -> Self {
        let ok = checks.iter().all(|c| c.status != Status::Fail);
        Report { ok, checks }
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        for c in &self.checks {
            let tag = match c.status {
                Status::Ok => "ok  ",
                Status::Warn => "warn",
                Status::Fail => "FAIL",
            };
            out.push_str(&format!("{tag} {}: {}\n", c.name, c.detail));
        }
        out
    }
}

fn item(name: impl Into<String>, status: Status, detail: impl Into<String>) -> Item {
    Item {
        name: name.into(),
        status,
        detail: detail.into(),
    }
}

/// Runs all checks against a valid config. Never panics on unreachable
/// services; those become `Fail` items.
pub async fn run(cfg: &Config) -> Report {
    let mut checks = vec![item("config", Status::Ok, "valid")];
    docker_checks(cfg, &mut checks).await;
    checks.push(updates_check(cfg));
    checks.push(hub_check(cfg).await);
    Report::new(checks)
}

/// Which update logs (`/var/log/*-updates.log`) would get a box. Never fails:
/// a host without them is normal.
fn updates_check(cfg: &Config) -> Item {
    let dir = std::path::Path::new(crate::files::UPDATES_DIR);
    if !crate::files::allowed(&cfg.allow, dir) {
        return item(
            "updates",
            Status::Warn,
            format!(
                "{} is not in allow; update logs are not read",
                dir.display()
            ),
        );
    }
    let found = crate::files::scan(dir);
    if found.is_empty() {
        return item(
            "updates",
            Status::Ok,
            format!("no {}/*-updates.log yet", dir.display()),
        );
    }
    let unreadable: Vec<String> = found
        .iter()
        .filter(|p| std::fs::File::open(p).is_err())
        .map(|p| p.display().to_string())
        .collect();
    if unreadable.is_empty() {
        let names: Vec<String> = found.iter().map(|p| p.display().to_string()).collect();
        item(
            "updates",
            Status::Ok,
            format!("following {}", names.join(", ")),
        )
    } else {
        item(
            "updates",
            Status::Warn,
            format!("cannot read {}", unreadable.join(", ")),
        )
    }
}

/// Runs one Docker call under `STEP_TIMEOUT`. On error or timeout pushes a
/// `Fail` item for "docker" and returns `Err(())`.
async fn step<T, E: std::fmt::Display>(
    out: &mut Vec<Item>,
    fut: impl std::future::Future<Output = Result<T, E>>,
    err_detail: impl FnOnce(E) -> String,
    timeout_detail: &str,
) -> Result<T, ()> {
    match tokio::time::timeout(STEP_TIMEOUT, fut).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => {
            out.push(item("docker", Status::Fail, err_detail(e)));
            Err(())
        }
        Err(_) => {
            out.push(item("docker", Status::Fail, timeout_detail));
            Err(())
        }
    }
}

async fn docker_checks(cfg: &Config, out: &mut Vec<Item>) {
    let source = match DockerSource::connect(cfg.docker_host.as_deref()) {
        Ok(s) => s,
        Err(e) if cfg.docker_host.is_none() && DockerSource::socket_missing(&e) => {
            out.push(item(
                "docker",
                Status::Warn,
                format!(
                    "not found ({e}): sending host CPU/RAM only; \
                     container logs start once Docker runs"
                ),
            ));
            return;
        }
        Err(e) => {
            out.push(item("docker", Status::Fail, format!("cannot connect: {e}")));
            return;
        }
    };
    let Ok(docker) = step(
        out,
        source.client().clone().negotiate_version(),
        |e| format!("unreachable: {e}"),
        "unreachable: timed out",
    )
    .await
    else {
        return;
    };
    let Ok(version) = step(
        out,
        docker.version(),
        |e| format!("version failed: {e}"),
        "version timed out",
    )
    .await
    else {
        return;
    };
    let opts = ListContainersOptionsBuilder::default().all(true).build();
    let Ok(list) = step(
        out,
        docker.list_containers(Some(opts)),
        |e| format!("list failed: {e}"),
        "list timed out",
    )
    .await
    else {
        return;
    };
    out.push(item(
        "docker",
        Status::Ok,
        format!(
            "reachable, {} {}, API {}, {} containers",
            version.platform.map(|p| p.name).unwrap_or_default(),
            version.version.unwrap_or_default(),
            version.api_version.unwrap_or_default(),
            list.len()
        ),
    ));
    for c in list {
        let Some(id) = c.id else { continue };
        let name = c
            .names
            .and_then(|n| n.into_iter().next())
            .map(|n| n.trim_start_matches('/').to_string())
            .unwrap_or_else(|| id.chars().take(12).collect());
        let opts = LogsOptionsBuilder::default()
            .stdout(true)
            .stderr(true)
            .tail("1")
            .build();
        let mut stream = docker.logs(&id, Some(opts));
        let probe = tokio::time::timeout(LOG_PROBE_TIMEOUT, stream.next()).await;
        let (status, detail) = match probe {
            Ok(Some(Err(e))) => (Status::Warn, format!("logs not readable: {e}")),
            Err(_) => (Status::Warn, "logs not readable: timed out".to_string()),
            Ok(_) => (Status::Ok, "logs readable".to_string()),
        };
        out.push(item(format!("container {name}"), status, detail));
    }
}

async fn hub_check(cfg: &Config) -> Item {
    let lc = cfg.link_config();
    let target = format!(
        "{}:{}",
        cfg.hub_url.host_str().unwrap_or("?"),
        cfg.hub_url.port_or_known_default().unwrap_or(443)
    );
    match link::probe(&lc).await {
        Ok(host_id) => item(
            "hub",
            Status::Ok,
            format!("{target} reachable, fingerprint matches, token accepted (host {host_id})"),
        ),
        Err(LinkError::Rejected(m)) => item("hub", Status::Fail, format!("{target} rejected: {m}")),
        Err(LinkError::Transport(m)) => {
            item("hub", Status::Fail, format!("{target} unreachable: {m}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warn_keeps_report_ok() {
        let r = Report::new(vec![
            item("config", Status::Ok, "valid"),
            item("docker", Status::Warn, "not found"),
        ]);
        assert!(r.ok);
    }
}
