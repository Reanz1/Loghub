//! Collector enrolment, listing and revocation.
//!
//! The token is returned once, by `POST /api/v1/collectors`; only its SHA-256
//! is stored. Never log tokens here.

// Handlers return `Result<_, Response>` so `?` yields the JSON error body.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::fmt::Display;
use std::net::{IpAddr, Ipv4Addr};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router, middleware};
use loghub_tls::Fingerprint;
use serde::{Deserialize, Deserializer};
use serde_json::json;
use url::{Host, Url};

use super::snapshot::version_cipher;
use crate::auth::{JsonBody, error, internal_in};
use crate::crypto::tokens;
use crate::dialer::{LinkState, normalize_addr};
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
        .route("/api/v1/collectors/{id}", delete(revoke).patch(update))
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
    /// Listen mode: where the hub dials the collector.
    address: Option<String>,
    /// Listen mode: pin the collector's certificate up front.
    peer_fingerprint: Option<String>,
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
    # is retried about once a minute: stop the container then (dial mode only).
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
      # OS update-log boxes: only /var/log/*-updates.log is read.
      # Remove this line if you don't want them. SELinux hosts: add ,z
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

/// The listen-mode snippet: the same service as
/// `deploy/collector/compose.listen.yaml` with this enrolment's values.
fn compose_listen_snippet(
    listen: &str,
    port: &str,
    allow_from: Option<&str>,
    token: &str,
    fingerprint: &str,
) -> String {
    let allow = allow_from.unwrap_or("");
    format!(
        "services:
  loghub-collector:
    image: docker.io/randomsi/loghub-collector:latest
    container_name: loghub-collector
    # Come back after a reboot or Docker restart.
    restart: unless-stopped
    environment:
      LOGHUB_MODE: \"listen\"
      LOGHUB_LISTEN: \"{listen}\"
      # Only this address may connect: the hub's. Rootless engines hide the
      # caller's address, so leave LOGHUB_ALLOW_FROM empty there or use host
      # networking.
      LOGHUB_ALLOW_FROM: \"{allow}\"
      LOGHUB_TOKEN: \"{token}\"
      LOGHUB_FINGERPRINT: \"{fingerprint}\"
    # A published port bypasses the host's INPUT firewall rules: filter it in
    # the DOCKER-USER chain, or publish it on this host's own IP only
    # (\"<collector IP>:{port}:{port}\").
    ports:
      - \"{port}:{port}\"
    volumes:
      # `:ro` does not make the Docker API read-only: anything that reaches
      # the socket can control Docker. The read-only guarantee is the
      # collector's code, which only lists containers and reads logs and
      # stats. For defence in depth, put a socket proxy that allows only
      # read endpoints in front and set DOCKER_HOST (tcp://...) to it.
      - /var/run/docker.sock:/var/run/docker.sock:ro
      # OS update-log boxes: only /var/log/*-updates.log is read.
      # Remove this line if you don't want them. SELinux hosts: add ,z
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

/// The hub's host when it is an IP literal: the address a listen-mode
/// collector should accept. None for names, loopback and unspecified
/// addresses (a collector never sees the hub as those).
fn allow_from(hub_url: &str) -> Option<IpAddr> {
    let ip = match Url::parse(hub_url).ok()?.host()? {
        Host::Ipv4(a) => IpAddr::V4(a),
        Host::Ipv6(a) => IpAddr::V6(a),
        Host::Domain(_) => return None,
    };
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// `--listen` value and `--allow-from` IP for a collector dialed at the
/// normalized `addr`. An IPv6 literal listens on `[::]`. The hub's IP is
/// only suggested when its family matches the address (a name may resolve
/// to either, so it matches both).
fn listen_args(addr: &str, hub_url: &str) -> (String, Option<IpAddr>) {
    let (host, port) = addr.rsplit_once(':').unwrap_or((addr, ""));
    let v6 = host.starts_with('[');
    let v4 = host.parse::<Ipv4Addr>().is_ok();
    let listen = if v6 {
        format!("[::]:{port}")
    } else {
        format!("0.0.0.0:{port}")
    };
    let allow = allow_from(hub_url).filter(|ip| match (v4, v6) {
        (true, _) => ip.is_ipv4(),
        (_, true) => ip.is_ipv6(),
        _ => true,
    });
    (listen, allow)
}

/// The port of a normalized `host:port` address.
fn port_of(addr: &str) -> &str {
    addr.rsplit_once(':').map_or("", |(_, p)| p)
}

/// Enrolment outcome inside the store call.
enum Enrolled {
    Created(CollectorId, HostId),
    NoHost,
    HostHasCollector,
    AddressInUse,
}

async fn enrol(
    State(st): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    JsonBody(body): JsonBody<EnrolBody>,
) -> Result<Response, Response> {
    let address = match body.address.as_deref() {
        Some(a) => Some(
            normalize_addr(a)
                .ok_or_else(|| error(StatusCode::UNPROCESSABLE_ENTITY, "bad_address"))?,
        ),
        None => None,
    };
    let peer = match body.peer_fingerprint.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(f) => Some(
            f.parse::<Fingerprint>()
                .map_err(|_| error(StatusCode::UNPROCESSABLE_ENTITY, "bad_fingerprint"))?,
        ),
    };
    let target = target(body)?;
    // Resolve the URL first so a bad Host creates nothing.
    let hub_url = hub_url(&st, &headers, &uri).await?;
    let link = address.clone();
    let (token, hash) = tokens::new_collector_token();
    let created = store::blocking(st.store.clone(), move |s| {
        if let Some(addr) = &link
            && s.list_collectors()?
                .iter()
                .any(|c| c.dial_addr.as_deref() == Some(addr))
        {
            return Ok(Enrolled::AddressInUse);
        }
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
        if let Some(addr) = &link {
            match s.set_collector_link(&collector, Some(addr), peer.as_ref()) {
                Ok(()) => {}
                // Lost a race for the address: undo this enrolment.
                Err(StoreError::AlreadyExists) => {
                    s.delete_collector(&collector)?;
                    return Ok(Enrolled::AddressInUse);
                }
                Err(e) => return Err(e),
            }
        }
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
        Ok(Enrolled::AddressInUse) => return Err(error(StatusCode::CONFLICT, "address_in_use")),
        Err(e) => return Err(internal(e)),
    };
    tracing::info!(collector = %collector.0, host = %host.0, "collector enrolled");
    if address.is_some() {
        st.dialer.poke();
    }
    let fingerprint = st.tls_fingerprint.to_string();
    let listen = address.as_deref().map(|a| listen_args(a, &hub_url));
    let allow = listen
        .as_ref()
        .and_then(|(_, ip)| ip.map(|ip| ip.to_string()));
    let (args, docker_compose) = match (&address, &listen) {
        (Some(addr), Some((listen, _))) => {
            let port = port_of(addr);
            let allow_arg = allow
                .as_deref()
                .map_or(String::new(), |ip| format!(" --allow-from {ip}"));
            (
                format!("--listen {listen}{allow_arg} --token {token} --fingerprint {fingerprint}"),
                compose_listen_snippet(listen, port, allow.as_deref(), &token, &fingerprint),
            )
        }
        _ => (
            format!("--hub-url {hub_url} --token {token} --fingerprint {fingerprint}"),
            compose_snippet(&hub_url, &token, &fingerprint),
        ),
    };
    let systemd = format!("sudo ./install.sh {args}");
    // Alpine has no sudo by default: run as root (su or doas).
    let openrc = format!("./install.sh --init openrc {args}");
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "collector_id": collector.0,
            "host_id": host.0,
            "token": token,
            "fingerprint": fingerprint,
            "hub_url": hub_url,
            "mode": if address.is_some() { "listen" } else { "dial" },
            "address": address,
            "allow_from": allow,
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
            let link = r.dial_addr.as_ref().map(|_| {
                let (state, detail, since_ms) = match st.dialer.status(&r.id) {
                    Some(l) => (l.state, l.detail, l.since_ms),
                    None => (LinkState::Connecting, String::new(), crate::now_ms()),
                };
                json!({ "state": state, "detail": detail, "since_ms": since_ms })
            });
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
                "mode": if r.dial_addr.is_some() { "listen" } else { "dial" },
                "address": r.dial_addr,
                "peer_fingerprint": r.peer_fingerprint.map(|f| f.to_string()),
                "link": link,
            })
        })
        .collect();
    Ok(Json(json!({ "collectors": collectors })).into_response())
}

/// `address` absent leaves the address alone; `null` switches to dial mode.
#[derive(Deserialize)]
struct UpdateBody {
    #[serde(default, deserialize_with = "present")]
    address: Option<Option<String>>,
    forget_fingerprint: Option<bool>,
}

fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

async fn update(
    State(st): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<UpdateBody>,
) -> Result<Response, Response> {
    let forget = body.forget_fingerprint == Some(true);
    if body.address.is_none() && !forget {
        return Err(error(StatusCode::UNPROCESSABLE_ENTITY, "bad_request"));
    }
    let address = match body.address {
        Some(Some(a)) => {
            Some(Some(normalize_addr(&a).ok_or_else(|| {
                error(StatusCode::UNPROCESSABLE_ENTITY, "bad_address")
            })?))
        }
        other => other.map(|_| None),
    };
    let id = CollectorId(id);
    let target = id.clone();
    let res = store::blocking(st.store.clone(), move |s| {
        let row = s
            .list_collectors()?
            .into_iter()
            .find(|c| c.id == target)
            .ok_or(StoreError::NotFound)?;
        let addr = address.unwrap_or(row.dial_addr);
        let peer = if forget { None } else { row.peer_fingerprint };
        s.set_collector_link(&target, addr.as_deref(), peer.as_ref())
    })
    .await;
    match res {
        Ok(()) => {}
        Err(StoreError::NotFound) => return Err(error(StatusCode::NOT_FOUND, "not_found")),
        Err(StoreError::AlreadyExists) => {
            return Err(error(StatusCode::CONFLICT, "address_in_use"));
        }
        Err(e) => return Err(internal(e)),
    }
    st.registry.kick(&id);
    st.dialer.poke();
    tracing::info!(collector = %id.0, "collector link settings changed");
    Ok(StatusCode::NO_CONTENT.into_response())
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
    fn compose_listen_snippet_matches_the_deploy_file() {
        let file = include_str!("../../../../deploy/collector/compose.listen.yaml");
        let file = &file[file.find("services:").unwrap()..];
        let filled = file
            .replace("192.0.2.10", "192.0.2.20")
            .replace("8444", "9444")
            .replace("lhc_replace_me", "lhc_tok")
            .replace("sha256:replace-with-64-hex-characters", "sha256:ab");
        assert_eq!(
            compose_listen_snippet(
                "0.0.0.0:9444",
                "9444",
                Some("192.0.2.20"),
                "lhc_tok",
                "sha256:ab"
            ),
            filled
        );
        assert!(
            compose_listen_snippet("0.0.0.0:8444", "8444", None, "t", "f")
                .contains("LOGHUB_ALLOW_FROM: \"\"\n")
        );
        assert!(
            compose_listen_snippet("[::]:8444", "8444", None, "t", "f")
                .contains("LOGHUB_LISTEN: \"[::]:8444\"\n")
        );
    }

    #[test]
    fn allow_from_rules() {
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        assert_eq!(allow_from("wss://192.0.2.10:8443"), ip("192.0.2.10"));
        assert_eq!(allow_from("wss://[2001:db8::1]:8443"), ip("2001:db8::1"));
        assert_eq!(allow_from("wss://hub.lan:8443"), None);
        // Loopback and unspecified: never the address a collector sees.
        assert_eq!(allow_from("wss://127.0.0.1:8443"), None);
        assert_eq!(allow_from("wss://[::1]:8443"), None);
        assert_eq!(allow_from("wss://0.0.0.0:8443"), None);
        assert_eq!(allow_from("wss://[::]:8443"), None);
    }

    #[test]
    fn listen_args_follow_the_dial_address_family() {
        let v4_hub = "wss://192.0.2.10:8443";
        let v6_hub = "wss://[2001:db8::10]:8443";
        let args = |addr, hub| {
            let (listen, allow) = listen_args(addr, hub);
            (listen, allow.map(|a| a.to_string()))
        };
        assert_eq!(
            args("192.0.2.50:8444", v4_hub),
            ("0.0.0.0:8444".into(), Some("192.0.2.10".into()))
        );
        assert_eq!(
            args("[2001:db8::50]:9444", v6_hub),
            ("[::]:9444".into(), Some("2001:db8::10".into()))
        );
        // Mixed families: the collector would see another address of the hub.
        assert_eq!(
            args("[2001:db8::50]:8444", v4_hub),
            ("[::]:8444".into(), None)
        );
        assert_eq!(
            args("192.0.2.50:8444", v6_hub),
            ("0.0.0.0:8444".into(), None)
        );
        // A name: either family; the hub's IP is the best guess.
        assert_eq!(
            args("collector.lan:8444", v4_hub),
            ("0.0.0.0:8444".into(), Some("192.0.2.10".into()))
        );
        assert_eq!(
            args("192.0.2.50:8444", "wss://hub.lan:8443"),
            ("0.0.0.0:8444".into(), None)
        );
    }

    #[test]
    fn enrol_body_rules() {
        let b = |h: Option<&str>, n: Option<&str>| EnrolBody {
            host_id: h.map(str::to_string),
            new_host_name: n.map(str::to_string),
            address: None,
            peer_fingerprint: None,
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
