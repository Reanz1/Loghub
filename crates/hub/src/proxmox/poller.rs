//! Background poll of the Proxmox guest inventory.

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use loghub_proto::HostMetrics;
use serde_json::json;
use tokio::task::JoinHandle;

use super::client::{GuestInfo, ProxmoxError};
use super::{CONFIG_SETTING, ProxmoxConfig, STATUS_SETTING};
use crate::ingest::LiveEvent;
use crate::now_ms;
use crate::state::AppState;
use crate::store::{self, HostId, Origin, StoreError};

/// Time between polls.
pub const POLL_INTERVAL: Duration = Duration::from_secs(10);

/// `(node, vmid, name, status)` of every guest seen by the last poll.
pub type Inventory = BTreeSet<(String, u32, String, String)>;

/// Starts the poller. The first poll runs immediately.
pub fn spawn(state: AppState) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut last = None;
        let mut tick = tokio::time::interval(POLL_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            poll_once(&state, &mut last).await;
        }
    })
}

/// One poll cycle. Does nothing while no config or no pinned fingerprint is
/// stored. `last` is the inventory of the previous successful poll.
pub async fn poll_once(st: &AppState, last: &mut Option<Inventory>) {
    let stored = match store::blocking(st.store.clone(), |s| s.get_setting(CONFIG_SETTING)).await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "proxmox poller: cannot read settings");
            return;
        }
    };
    let Some(stored) = stored else { return };
    let cfg = match ProxmoxConfig::from_json(&stored) {
        Some(c) => c,
        None => return record_failure(st, ProxmoxError::BadConfig).await,
    };
    if cfg.fingerprint.is_none() {
        return;
    }
    let result = match cfg.client(&st.secrets) {
        Ok(client) => client.list_resources().await,
        Err(e) => Err(e),
    };
    match result {
        Ok(guests) => match apply(st, guests, last).await {
            Ok(()) => record_success(st).await,
            Err(e) => {
                tracing::error!(error = %e, "proxmox poller: store error");
                record_failure_text(st, "store error".to_string()).await
            }
        },
        Err(e) => record_failure(st, e).await,
    }
}

/// Stores guests and their samples, then publishes live events.
async fn apply(
    st: &AppState,
    guests: Vec<GuestInfo>,
    last: &mut Option<Inventory>,
) -> Result<(), StoreError> {
    let ts_ms = now_ms();
    let samples = store::blocking(st.store.clone(), move |s| {
        let list: Vec<_> = guests.iter().map(|g| g.guest.clone()).collect();
        s.upsert_proxmox_guests(&list)?;
        // A successful poll is the whole inventory: linked hosts missing
        // from it were deleted in Proxmox and are shown as removed.
        let present: Vec<(String, u32)> = list.iter().map(|g| (g.node.clone(), g.vmid)).collect();
        s.mark_missing_guests_removed(&present)?;
        let ids: HashMap<(String, u32), HostId> = s
            .list_hosts()?
            .into_iter()
            .filter_map(|h| Some(((h.proxmox_node?, h.proxmox_vmid?), h.id)))
            .collect();
        let mut samples = Vec::new();
        for g in &guests {
            let (Some(cpu_pct), Some(mem_pct)) = (g.guest.cpu_pct, g.guest.mem_pct) else {
                continue;
            };
            let Some(id) = ids.get(&(g.guest.node.clone(), g.guest.vmid)) else {
                continue;
            };
            let m = HostMetrics {
                ts_ms,
                cpu_pct,
                mem_pct,
                mem_used_bytes: g.mem_used_bytes,
                mem_total_bytes: g.mem_total_bytes,
            };
            s.record_metrics(id, Origin::Proxmox, &m, &[])?;
            samples.push((id.clone(), m));
        }
        let inv: Inventory = guests
            .into_iter()
            .map(|g| (g.guest.node, g.guest.vmid, g.guest.name, g.guest.status))
            .collect();
        Ok::<_, StoreError>((samples, inv))
    })
    .await?;
    let (samples, inv) = samples;
    for (host, host_metrics) in samples {
        // An error only means nobody is listening.
        let _ = st.live.send(LiveEvent::Metrics {
            host,
            origin: Origin::Proxmox,
            host_metrics,
            sources: Vec::new().into(),
        });
    }
    if last.as_ref() != Some(&inv) {
        let _ = st.live.send(LiveEvent::InventoryChanged);
    }
    *last = Some(inv);
    Ok(())
}

async fn previous_status(st: &AppState) -> Option<serde_json::Value> {
    store::blocking(st.store.clone(), |s| s.get_setting(STATUS_SETTING))
        .await
        .ok()
        .flatten()
}

async fn write_status(st: &AppState, v: serde_json::Value) {
    if let Err(e) =
        store::blocking(st.store.clone(), move |s| s.set_setting(STATUS_SETTING, &v)).await
    {
        tracing::error!(error = %e, "proxmox poller: cannot write status");
    }
}

async fn record_success(st: &AppState) {
    write_status(
        st,
        json!({"ok": true, "last_error": null, "last_ok_ms": now_ms()}),
    )
    .await;
}

async fn record_failure(st: &AppState, e: ProxmoxError) {
    record_failure_text(st, e.to_string()).await
}

async fn record_failure_text(st: &AppState, text: String) {
    let prev = previous_status(st).await;
    let last_ok = prev
        .as_ref()
        .and_then(|p| p.get("last_ok_ms").cloned())
        .unwrap_or(serde_json::Value::Null);
    // Log a failure once per distinct text, not every 10 s.
    let seen_before = prev
        .as_ref()
        .is_some_and(|p| p["ok"] == false && p["last_error"] == text.as_str());
    if !seen_before {
        tracing::warn!(error = %text, "proxmox poll failed");
    }
    write_status(
        st,
        json!({"ok": false, "last_error": text, "last_ok_ms": last_ok}),
    )
    .await;
}
