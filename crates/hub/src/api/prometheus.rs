//! Prometheus text exposition of the dashboard snapshot (`read:metrics`).
//!
//! Same data as the summary: [`dashboard::snapshot`](super::dashboard).
//! Stale samples and missing figures are omitted, so Prometheus marks the
//! series stale instead of graphing an old value.
//!
//! Labels are API surface: guest families carry `guest`, `kind`, `node`,
//! `vmid`; container families `guest`, `node`, `container`, `stack` (the
//! error count: `guest`, `node`, `container`); the collector family
//! `guest`, `node`. `node` and `vmid` are empty for standalone hosts, so
//! same-named guests on two nodes stay distinct series.

// Handlers return `Result<_, Response>` so `?` yields the JSON error body.
#![allow(clippy::result_large_err)]

use std::fmt::Write;

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use loghub_proto::SourceState;

use super::dashboard::{HostView, spawn_snapshot};
use super::openapi::ErrorBody;
use super::settings::load_api;
use crate::auth::scope::Scope;
use crate::auth::{error, internal_in, need};
use crate::now_ms;
use crate::state::AppState;

const CONTENT_TYPE: &str = "text/plain; version=0.0.4";

/// Public route. Mount behind [`require_api`](crate::auth::require_api).
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/metrics", get(metrics))
        .route_layer(need(Scope::ReadMetrics))
}

#[utoipa::path(
    get,
    path = "/api/v1/metrics",
    tag = "prometheus",
    description = "Prometheus text exposition (version 0.0.4) of host and container CPU/RAM. Stale samples are omitted. Required scope: read:metrics. Can be switched off in the API settings. Families (all gauges) and labels: `loghub_guest_up` (Proxmox guests only), `loghub_guest_cpu_percent`, `loghub_guest_memory_percent`: `guest`, `kind`, `node`, `vmid`; `loghub_container_up`, `loghub_container_cpu_percent`, `loghub_container_memory_percent`: `guest`, `node`, `container`, `stack`; `loghub_container_log_errors_last_hour`: `guest`, `node`, `container`; `loghub_collector_online`: `guest`, `node`. `node`, `vmid` and `stack` are empty when unknown.",
    responses(
        (status = 200, description = "Text exposition.", content_type = "text/plain; version=0.0.4", body = String),
        (status = 404, description = "Endpoint disabled in the API settings.", body = ErrorBody), (status = 401, description = "Missing, invalid, expired or revoked credential.", body = ErrorBody), (status = 403, description = "Credential lacks the required scope.", body = ErrorBody)
    ),
    security(("bearerAuth" = [])),
    extensions(("x-scope" = json!("read:metrics"))),
)]
async fn metrics(State(st): State<AppState>) -> Result<Response, Response> {
    let enabled = load_api(&st)
        .await
        .map_err(|e| internal_in("prometheus", e))?
        .prometheus_enabled;
    if !enabled {
        return Err(error(StatusCode::NOT_FOUND, "disabled"));
    }
    let hosts = spawn_snapshot(st, now_ms(), true)
        .await
        .map_err(|e| internal_in("prometheus", e))?;
    Ok(([(header::CONTENT_TYPE, CONTENT_TYPE)], render(&hosts)).into_response())
}

/// Label value escaped per the text exposition format.
fn escape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out
}

struct Family {
    name: &'static str,
    help: &'static str,
    body: String,
}

impl Family {
    fn new(name: &'static str, help: &'static str) -> Family {
        Family {
            name,
            help,
            body: String::new(),
        }
    }

    fn sample(&mut self, labels: &[(&str, &str)], value: impl std::fmt::Display) {
        let _ = write!(self.body, "{}{{", self.name);
        for (i, (k, v)) in labels.iter().enumerate() {
            if i > 0 {
                self.body.push(',');
            }
            let _ = write!(self.body, "{k}=\"{}\"", escape(v));
        }
        let _ = writeln!(self.body, "}} {value}");
    }

    fn finish(&self, out: &mut String) {
        let _ = writeln!(out, "# HELP {} {}", self.name, self.help);
        let _ = writeln!(out, "# TYPE {} gauge", self.name);
        out.push_str(&self.body);
    }
}

/// A finite float as exposition text; `None` for NaN and infinities.
fn num(x: f32) -> Option<f32> {
    x.is_finite().then_some(x)
}

fn render(hosts: &[HostView]) -> String {
    let mut guest_up = Family::new("loghub_guest_up", "1 when the guest is running, else 0.");
    let mut guest_cpu = Family::new("loghub_guest_cpu_percent", "Guest CPU use in percent.");
    let mut guest_mem = Family::new(
        "loghub_guest_memory_percent",
        "Guest memory use in percent.",
    );
    let mut c_up = Family::new(
        "loghub_container_up",
        "1 when the container is running, else 0.",
    );
    let mut c_cpu = Family::new(
        "loghub_container_cpu_percent",
        "Container CPU use in percent.",
    );
    let mut c_mem = Family::new(
        "loghub_container_memory_percent",
        "Container memory use in percent.",
    );
    let mut online = Family::new(
        "loghub_collector_online",
        "1 when the guest's collector is connected, else 0.",
    );
    let mut errors = Family::new(
        "loghub_container_log_errors_last_hour",
        "Error lines logged by the container in the last hour.",
    );
    for h in hosts {
        let node = h.node.as_deref().unwrap_or("");
        let vmid = h.vmid.map(|v| v.to_string()).unwrap_or_default();
        let g = [
            ("guest", h.name.as_str()),
            ("kind", h.kind.as_str()),
            ("node", node),
            ("vmid", vmid.as_str()),
        ];
        if let Some(status) = &h.status {
            guest_up.sample(&g, u8::from(status == "running" && !h.removed));
        }
        if let Some(m) = h.metrics.as_ref().filter(|m| !m.stale) {
            if let Some(v) = num(m.cpu_pct) {
                guest_cpu.sample(&g, v);
            }
            if let Some(v) = num(m.mem_pct) {
                guest_mem.sample(&g, v);
            }
        }
        if let Some(c) = &h.collector {
            online.sample(
                &[("guest", h.name.as_str()), ("node", node)],
                u8::from(c.online),
            );
        }
        for s in &h.sources {
            let stack = s.stack.as_deref().unwrap_or("");
            let l = [
                ("guest", h.name.as_str()),
                ("node", node),
                ("container", s.name.as_str()),
                ("stack", stack),
            ];
            c_up.sample(&l, u8::from(s.state == SourceState::Running));
            if let Some(m) = s.metrics.as_ref().filter(|m| !m.stale) {
                if let Some(v) = num(m.cpu_pct) {
                    c_cpu.sample(&l, v);
                }
                if let Some(v) = num(m.mem_pct) {
                    c_mem.sample(&l, v);
                }
            }
            errors.sample(&l[..3], s.errors_1h);
        }
    }
    let mut out = String::new();
    for f in [
        &guest_up, &guest_cpu, &guest_mem, &c_up, &c_cpu, &c_mem, &online, &errors,
    ] {
        f.finish(&mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::escape;

    #[test]
    fn escapes_label_values() {
        assert_eq!(escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
