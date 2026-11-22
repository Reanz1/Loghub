//! Storage behind the [`Store`] trait. The store never masks: callers mask
//! before `insert_lines`, and text is stored verbatim.

use std::collections::HashMap;
use std::sync::Arc;

use loghub_proto::{ContainerMetrics, HostMetrics, Level, LogLine, SourceInfo, Stream};
use serde::{Deserialize, Serialize};

use crate::auth::scope::Scope;

pub mod sqlite;
#[cfg(test)]
mod tests;

pub use sqlite::SqliteStore;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("already exists")]
    AlreadyExists,
    #[error("not found")]
    NotFound,
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("corrupt data: {0}")]
    Corrupt(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HostId(pub String);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CollectorId(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SourceId(pub i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Collector,
    Proxmox,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestKind {
    Qemu,
    Lxc,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProxmoxGuest {
    pub node: String,
    pub vmid: u32,
    pub kind: GuestKind,
    pub name: String,
    pub status: String,
    pub cpu_pct: Option<f32>,
    pub mem_pct: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostRow {
    pub id: HostId,
    pub name: String,
    /// "qemu", "lxc" or "standalone".
    pub kind: String,
    pub proxmox_node: Option<String>,
    pub proxmox_vmid: Option<u32>,
    pub status: String,
    pub color_tag: Option<String>,
}

/// Collector metadata. The token hash is deliberately not part of this type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectorRow {
    pub id: CollectorId,
    pub host_id: HostId,
    pub created_ms: i64,
    pub last_seen_ms: Option<i64>,
    pub version: Option<String>,
    pub cipher: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceRow {
    pub id: SourceId,
    pub info: SourceInfo,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredLine {
    pub id: i64,
    pub source_id: SourceId,
    pub ts_ms: i64,
    pub level: Level,
    pub stream: Stream,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HostSample {
    pub ts_ms: i64,
    pub cpu_pct: f32,
    pub mem_pct: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceSample {
    pub ts_ms: i64,
    pub cpu_pct: f32,
    pub cpu_docker_pct: f32,
    pub mem_pct: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PerOrigin<T> {
    pub collector: Option<T>,
    pub proxmox: Option<T>,
}

impl<T> Default for PerOrigin<T> {
    fn default() -> Self {
        Self {
            collector: None,
            proxmox: None,
        }
    }
}

/// Latest sample per (owner, origin). Origin preference is applied by callers.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LatestMetrics {
    pub hosts: HashMap<HostId, PerOrigin<HostSample>>,
    pub sources: HashMap<SourceId, PerOrigin<SourceSample>>,
}

/// An API token as listed; the hash is never exposed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiTokenRow {
    pub id: i64,
    pub name: String,
    pub scopes: Vec<Scope>,
    pub created_ms: i64,
    pub expires_ms: Option<i64>,
    pub last_used_ms: Option<i64>,
    pub revoked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRow {
    pub id_hash: [u8; 32],
    pub csrf: String,
    pub created_ms: i64,
    pub expires_ms: i64,
    pub last_seen_ms: i64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminRow {
    pub username: String,
    pub password_hash: String,
}

// Keep the password hash out of logs.
impl std::fmt::Debug for AdminRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdminRow")
            .field("username", &self.username)
            .field("password_hash", &"<redacted>")
            .finish()
    }
}

/// Filters for [`Store::query_logs`]. `None` means no filter.
#[derive(Clone, Debug, Default)]
pub struct LogQuery {
    pub sources: Option<Vec<SourceId>>,
    /// Inclusive bounds on `ts_ms`.
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    /// Case-insensitive literal substring.
    pub q: Option<String>,
    /// Lines at this severity or worse. `unknown` lines never match.
    pub min_level: Option<Level>,
    pub before_id: Option<i64>,
    pub limit: u32,
}

pub trait Store: Send + Sync {
    // Hosts
    fn upsert_proxmox_guests(&self, guests: &[ProxmoxGuest]) -> Result<()>;
    /// Sets status `removed` on Proxmox-linked hosts whose `(node, vmid)` is
    /// not in `present` (the result of a successful poll). Returns how many
    /// hosts changed.
    fn mark_missing_guests_removed(&self, present: &[(String, u32)]) -> Result<u64>;
    fn create_standalone_host(&self, name: &str) -> Result<HostId>;
    fn list_hosts(&self) -> Result<Vec<HostRow>>;

    // Collectors
    fn create_collector(&self, host: &HostId, token_hash: &[u8; 32]) -> Result<CollectorId>;
    fn collector_by_token(&self, hash: &[u8; 32]) -> Result<Option<CollectorRow>>;
    fn touch_collector(
        &self,
        id: &CollectorId,
        version: &str,
        cipher: &str,
        ts_ms: i64,
    ) -> Result<()>;
    fn list_collectors(&self) -> Result<Vec<CollectorRow>>;
    /// Deletes the collector only; its host, sources and logs stay.
    fn delete_collector(&self, id: &CollectorId) -> Result<()>;

    // Sources
    /// Returns `(key, id)` per input source. Ids are stable per (host, key).
    fn upsert_sources(
        &self,
        host: &HostId,
        sources: &[SourceInfo],
    ) -> Result<Vec<(String, SourceId)>>;
    fn list_sources(&self, host: &HostId) -> Result<Vec<SourceRow>>;
    fn source_exists(&self, id: SourceId) -> Result<bool>;

    // Logs
    /// One transaction; returns row ids in input order.
    fn insert_lines(&self, lines: &[(SourceId, LogLine)]) -> Result<Vec<i64>>;
    /// Lines with id < `before` (or the newest when `None`), oldest first.
    fn logs_before(
        &self,
        source: SourceId,
        before: Option<i64>,
        limit: u32,
    ) -> Result<Vec<StoredLine>>;
    /// The newest `limit` lines matching `q`, oldest first, with their source.
    fn query_logs(&self, q: &LogQuery) -> Result<Vec<(SourceId, StoredLine)>>;
    /// Lines at level `error` with `ts_ms >= since_ms`, counted per source
    /// (sources with none are absent).
    fn error_counts_since(&self, since_ms: i64) -> Result<HashMap<SourceId, u32>>;
    /// Deletes lines with `ts_ms < cutoff_ms`; returns how many.
    fn prune_logs_before(&self, cutoff_ms: i64) -> Result<u64>;

    // Metrics
    /// Updates the latest sample per (owner, origin). History is not kept
    /// in phase 1.
    fn record_metrics(
        &self,
        host: &HostId,
        origin: Origin,
        host_metrics: &HostMetrics,
        containers: &[(SourceId, ContainerMetrics)],
    ) -> Result<()>;
    fn latest_metrics(&self) -> Result<LatestMetrics>;

    // Settings
    fn get_setting(&self, key: &str) -> Result<Option<serde_json::Value>>;
    fn set_setting(&self, key: &str, value: &serde_json::Value) -> Result<()>;

    // Admin and sessions
    fn admin(&self) -> Result<Option<AdminRow>>;
    /// `StoreError::AlreadyExists` if an admin exists.
    fn create_admin(&self, username: &str, password_hash: &str) -> Result<()>;
    fn create_session(&self, session: &SessionRow) -> Result<()>;
    fn session(&self, id_hash: &[u8; 32]) -> Result<Option<SessionRow>>;
    /// Sets `last_seen_ms` and the (sliding) `expires_ms`.
    fn touch_session(&self, id_hash: &[u8; 32], ts_ms: i64, expires_ms: i64) -> Result<()>;
    fn delete_session(&self, id_hash: &[u8; 32]) -> Result<()>;

    // API tokens
    fn create_api_token(
        &self,
        name: &str,
        hash: &[u8; 32],
        scopes: &[Scope],
        expires_ms: Option<i64>,
        now_ms: i64,
    ) -> Result<i64>;
    fn api_token_by_hash(&self, hash: &[u8; 32]) -> Result<Option<ApiTokenRow>>;
    fn api_token_by_id(&self, id: i64) -> Result<Option<ApiTokenRow>>;
    fn list_api_tokens(&self) -> Result<Vec<ApiTokenRow>>;
    /// `false` if no token has `id` or it is already revoked.
    fn revoke_api_token(&self, id: i64) -> Result<bool>;
    fn touch_api_token(&self, id: i64, ts_ms: i64) -> Result<()>;
}

/// Run a blocking store call on the blocking pool. A panic in `f` propagates.
pub async fn blocking<R, F>(store: Arc<dyn Store>, f: F) -> R
where
    F: FnOnce(&dyn Store) -> R + Send + 'static,
    R: Send + 'static,
{
    match tokio::task::spawn_blocking(move || f(store.as_ref())).await {
        Ok(r) => r,
        Err(e) => match e.try_into_panic() {
            Ok(p) => std::panic::resume_unwind(p),
            Err(e) => panic!("blocking store task failed: {e}"),
        },
    }
}
