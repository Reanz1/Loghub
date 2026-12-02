//! Collector enrolment, listing and revocation.
//!
//! The token is returned once, by `POST /api/v1/collectors`; only its SHA-256
//! is stored. Never log tokens here.

// Handlers return `Result<_, Response>` so `?` yields the JSON error body.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::fmt::Display;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router, middleware};
use serde::Deserialize;
use serde_json::json;
use url::{Host, Url};

use super::snapshot::version_cipher;
use crate::auth::{JsonBody, error, internal_in};
use crate::crypto::tokens;
use crate::ingest::LiveEvent;
use crate::proxmox::{CONFIG_SETTING, ProxmoxConfig, poller};
use crate::state::AppState;
use crate::store::{self, CollectorId, HostDetach, HostId, Store, StoreError};

/// Longest standalone host name, in chars, after trimming.
pub const MAX_HOST_NAME_CHARS: usize = 64;
/// Setting overriding the hub URL given to collectors (a JSON string).
pub const PUBLIC_URL_SETTING: &str = "public_url";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/collectors", get(list).post(enrol))
        .route("/api/v1/collectors/{id}", delete(revoke))
        .route("/api/v1/hosts/{id}", delete(remove_host))
        .layer(middleware::map_response(super::no_store))
}

fn internal(e: impl Display) -> Response {
    internal_in("collectors api", e)
}

#[derive(Deserialize)]
struct EnrolBody {
    host_id: Option<String>,
    new_host_name: Option<String>,
}

enum Target {
    Existing(HostId),
    New(String),
}

fn target(body: EnrolBody) -> Result<Target, Response> {
    let bad = || error(StatusCode::UNPROCESSABLE_ENTITY, "bad_request");
    match (body.host_id, body.new_host_name) {
        (Some(id), None) => Ok(Target::Existing(HostId(id))),
        (None, Some(name)) => {
            let name = name.trim();
            let n = name.chars().count();
            if n == 0 || n > MAX_HOST_NAME_CHARS {
                return Err(bad());
            }
            Ok(Target::New(name.to_string()))
        }
        _ => Err(bad()),
    }
}

/// Only plain DNS names (after IDNA) and IP literals: the result is pasted
/// into shell commands and YAML.
fn safe_host(host: Host<&str>) -> Option<String> {
    match host {
        Host::Domain(d)
            if !d.is_empty()
                && d.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.') =>
        {
            Some(d.to_string())
        }
        Host::Domain(_) => None,
        Host::Ipv4(a) => Some(a.to_string()),
        Host::Ipv6(a) => Some(format!("[{a}]")),
    }
}

/// `wss://host:port` from an `https://` or `wss://` URL; path ignored.
pub fn hub_url_from(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "https" | "wss")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let port = url.port_or_known_default()?;
    Some(format!("wss://{}:{port}", safe_host(url.host()?)?))
}

/// `wss://host:port` from a request `Host` value (`host[:port]`).
fn hub_url_from_host(authority: &str) -> Option<String> {
    let ok = !authority.is_empty()
        && authority
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-.:[]".contains(&b));
    if !ok {
        return None;
    }
    hub_url_from(&format!("wss://{authority}"))
}

/// Setting `public_url`, else `--public-url`, else `wss://<request Host>`.
async fn hub_url(st: &AppState, headers: &HeaderMap, uri: &Uri) -> Result<String, Response> {
    let setting = store::blocking(st.store.clone(), |s| s.get_setting(PUBLIC_URL_SETTING))
        .await
        .map_err(internal)?;
    if let Some(v) = setting {
        return v
            .as_str()
            .and_then(hub_url_from)
            .ok_or_else(|| internal("setting public_url is not an https:// or wss:// URL"));
    }
    if let Some(u) = &st.public_url {
        return hub_url_from(u.as_str())
            .ok_or_else(|| internal("--public-url is not an https:// or wss:// URL"));
    }
    let authority = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| uri.authority().map(|a| a.as_str()));
    authority
        .and_then(hub_url_from_host)
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, "bad_host"))
}

/// The Docker-mode snippet: the same service as `deploy/collector/compose.yaml`
/// with this enrolment's values filled in.
fn compose_snippet(hub_url: &str, token: &str, fingerprint: &str) -> String {
    format!(
        "services:
  loghub-collector:
    image: docker.io/randomsi/loghub-collector:latest
    container_name: loghub-collector
    # Come back after a reboot or Docker restart. A rejected token (exit 3)
    # is retried about once a minute: stop the container then.
    restart: unless-stopped
    environment:
      LOGHUB_HUB_URL: \"{hub_url}\"
      LOGHUB_TOKEN: \"{token}\"
      LOGHUB_FINGERPRINT: \"{fingerprint}\"
    volumes:
      # `:ro` does not make the Docker API read-only: anything that reaches
      # the socket can control Docker. The read-only guarantee is the
      # collector's code, which only lists containers and reads logs and
      # stats. For defence in depth, put a socket proxy that allows only
      # read endpoints in front and set DOCKER_HOST (tcp://...) to it.
      - /var/run/docker.sock:/var/run/docker.sock:ro
      # Only /var/log/*-updates.log is read: one box per OS update log.
      - /var/log:/var/log:ro
      - collector-state:/var/lib/loghub-collector
    # The collector runs as UID 10001 and needs the group of the Docker socket.
    group_add:
      # replace with: getent group docker | cut -d: -f3
      - \"<DOCKER_GID>\"
    read_only: true
    cap_drop: [ALL]
    security_opt:
      - no-new-privileges:true

volumes:
  collector-state:
"
    )
}

/// Enrolment outcome inside the store call.
enum Enrolled {
    Created(CollectorId, HostId),
    NoHost,
    HostHasCollector,
}

async fn enrol(
    State(st): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    JsonBody(body): JsonBody<EnrolBody>,
) -> Result<Response, Response> {
    let target = target(body)?;
    // Resolve the URL first so a bad Host creates nothing.
    let hub_url = hub_url(&st, &headers, &uri).await?;
    let (token, hash) = tokens::new_collector_token();
    let created = store::blocking(st.store.clone(), move |s| {
        let host = match target {
            Target::Existing(id) => {
                if !s.list_hosts()?.iter().any(|h| h.id == id) {
                    return Ok(Enrolled::NoHost);
                }
                // One collector per host: a second one would mix two guests'
                // sources under one box.
                if s.list_collectors()?.iter().any(|c| c.host_id == id) {
                    return Ok(Enrolled::HostHasCollector);
                }
                id
            }
            Target::New(name) => s.create_standalone_host(&name)?,
        };
        let collector = s.create_collector(&host, &hash)?;
        Ok::<_, StoreError>(Enrolled::Created(collector, host))
    })
    .await;
    let (collector, host) = match created {
        Ok(Enrolled::Created(c, h)) => (c, h),
        // NotFound: the host was deleted since it was listed.
        Ok(Enrolled::NoHost) | Err(StoreError::NotFound) => {
            return Err(error(StatusCode::NOT_FOUND, "not_found"));
        }
        Ok(Enrolled::HostHasCollector) => {
            return Err(error(StatusCode::CONFLICT, "host_has_collector"));
        }
        Err(e) => return Err(internal(e)),
    };
    tracing::info!(collector = %collector.0, host = %host.0, "collector enrolled");
    let fingerprint = st.tls_fingerprint.to_string();
    let args = format!("--hub-url {hub_url} --token {token} --fingerprint {fingerprint}");
    let systemd = format!("sudo ./install.sh {args}");
    // Alpine has no sudo by default: run as root (su or doas).
    let openrc = format!("./install.sh --init openrc {args}");
    let docker_compose = compose_snippet(&hub_url, &token, &fingerprint);
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "collector_id": collector.0,
            "host_id": host.0,
            "token": token,
            "fingerprint": fingerprint,
            "hub_url": hub_url,
            "commands": {
                "systemd": systemd,
                "openrc": openrc,
                "docker_compose": docker_compose,
            },
        })),
    )
        .into_response())
}

async fn list(State(st): State<AppState>) -> Result<Response, Response> {
    let (rows, hosts) = store::blocking(st.store.clone(), |s| {
        Ok::<_, StoreError>((s.list_collectors()?, s.list_hosts()?))
    })
    .await
    .map_err(internal)?;
    let names: HashMap<HostId, String> = hosts.into_iter().map(|h| (h.id, h.name)).collect();
    let collectors: Vec<_> = rows
        .into_iter()
        .map(|r| {
            let live = st.registry.info(&r.id);
            let (version, cipher) = version_cipher(live.as_ref(), &r);
            json!({
                "id": r.id.0,
                "host_id": r.host_id.0,
                "host_name": names.get(&r.host_id),
                "created_ms": r.created_ms,
                "last_seen_ms": r.last_seen_ms,
                "online": live.is_some(),
                "version": version,
                "cipher": cipher,
                "connected_ms": live.as_ref().map(|i| i.connected_ms),
                "dropped": live.as_ref().map(|i| i.dropped),
            })
        })
        .collect();
    Ok(Json(json!({ "collectors": collectors })).into_response())
}

async fn revoke(State(st): State<AppState>, Path(id): Path<String>) -> Result<Response, Response> {
    let id = CollectorId(id);
    let target = id.clone();
    match store::blocking(st.store.clone(), move |s| s.delete_collector(&target)).await {
        Ok(()) => {}
        Err(StoreError::NotFound) => return Err(error(StatusCode::NOT_FOUND, "not_found")),
        Err(e) => return Err(internal(e)),
    }
    st.registry.kick(&id);
    st.dialer.poke();
    tracing::info!(collector = %id.0, "collector revoked");
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Deletes a host with its collectors, sources, logs and metrics. Refused
/// while Proxmox still lists the guest, as the next poll would add it back.
/// The collectors are disconnected before the slow log pruning starts.
async fn remove_host(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, Response> {
    let host = HostId(id);
    // Keeps a Proxmox apply from recording metrics for the host while it
    // goes. Lock order: APPLY_LOCK, then the store.
    let _guard = poller::APPLY_LOCK.lock().await;
    let id = host.clone();
    let detached = store::blocking(st.store.clone(), move |s| {
        s.detach_host_collectors(&id, proxmox_configured(s)?)
    })
    .await;
    let collectors = match detached {
        Ok(HostDetach::Detached(c)) => c,
        Ok(HostDetach::ReportedByProxmox) => {
            return Err(error(StatusCode::CONFLICT, "host_in_proxmox"));
        }
        Err(StoreError::NotFound) => return Err(error(StatusCode::NOT_FOUND, "not_found")),
        Err(e) => return Err(internal(e)),
    };
    kick_all(&st, &collectors);
    let id = host.clone();
    let late = store::blocking(st.store.clone(), move |s| s.purge_host(&id))
        .await
        .map_err(internal)?;
    kick_all(&st, &late);
    st.dialer.poke();
    st.publish(LiveEvent::InventoryChanged);
    tracing::info!(host = %host.0, collectors = collectors.len() + late.len(), "host removed");
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Whether a readable Proxmox config is stored.
fn proxmox_configured(s: &dyn Store) -> store::Result<bool> {
    Ok(s.get_setting(CONFIG_SETTING)?
        .as_ref()
        .and_then(ProxmoxConfig::from_json)
        .is_some())
}

fn kick_all(st: &AppState, collectors: &[CollectorId]) {
    for c in collectors {
        st.registry.kick(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_url_rules() {
        assert_eq!(
            hub_url_from("https://logs.example.org").as_deref(),
            Some("wss://logs.example.org:443")
        );
        assert_eq!(
            hub_url_from("wss://192.0.2.20:8443/x?y").as_deref(),
            Some("wss://192.0.2.20:8443")
        );
        assert_eq!(
            hub_url_from("https://[2001:db8::1]:9443").as_deref(),
            Some("wss://[2001:db8::1]:9443")
        );
        assert_eq!(hub_url_from("http://logs.example.org"), None);
        assert_eq!(hub_url_from("https://u:p@logs.example.org"), None);
        assert_eq!(hub_url_from("not a url"), None);

        assert_eq!(
            hub_url_from_host("192.0.2.10:8443").as_deref(),
            Some("wss://192.0.2.10:8443")
        );
        assert_eq!(
            hub_url_from_host("Logs.Example.org").as_deref(),
            Some("wss://logs.example.org:443")
        );
        for bad in [
            "", "a;b", "a b", "a/b", "a$(id)", "a`x`", "a\"b", "x@y", "a'b",
        ] {
            assert_eq!(hub_url_from_host(bad), None, "{bad}");
        }
    }

    #[test]
    fn compose_snippet_matches_the_deploy_file() {
        let file = include_str!("../../../../deploy/collector/compose.yaml");
        let file = &file[file.find("services:").unwrap()..];
        let filled = file
            .replace("wss://192.0.2.10:8443", "wss://192.0.2.20:8443")
            .replace("lhc_replace_me", "lhc_tok")
            .replace("sha256:replace-with-64-hex-characters", "sha256:ab");
        assert_eq!(
            compose_snippet("wss://192.0.2.20:8443", "lhc_tok", "sha256:ab"),
            filled
        );
    }

    #[test]
    fn enrol_body_rules() {
        let b = |h: Option<&str>, n: Option<&str>| EnrolBody {
            host_id: h.map(str::to_string),
            new_host_name: n.map(str::to_string),
        };
        assert!(matches!(
            target(b(Some("h"), None)),
            Ok(Target::Existing(_))
        ));
        assert!(matches!(target(b(None, Some(" n "))), Ok(Target::New(n)) if n == "n"));
        assert!(target(b(None, None)).is_err());
        assert!(target(b(Some("h"), Some("n"))).is_err());
        assert!(target(b(None, Some(" \t "))).is_err());
        assert!(target(b(None, Some(&"a".repeat(65)))).is_err());
        assert!(target(b(None, Some(&"é".repeat(64)))).is_ok());
    }
}
