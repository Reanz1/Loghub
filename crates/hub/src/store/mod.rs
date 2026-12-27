//! Storage behind the [`Store`] trait. The store never masks: callers mask
//! before `insert_lines`, and text is stored verbatim.

use std::collections::HashMap;
use std::sync::Arc;

use loghub_proto::{ContainerMetrics, HostMetrics, ImageInfo, Level, LogLine, SourceInfo, Stream};
use loghub_tls::Fingerprint;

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
    #[error(
        "this database was upgraded by a newer Loghub (schema {found}, this build supports \
         {supported}); restore a backup taken before the upgrade to run this version"
    )]
    Newer { found: usize, supported: usize },
    #[error("corrupt data: {0}")]
    Corrupt(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HostId(pub String);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CollectorId(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SourceId(pub i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Origin {
    Collector,
    Proxmox,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestKind {
    Qemu,
    Lxc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProxmoxGuest {
    pub node: String,
    pub vmid: u32,
    pub kind: GuestKind,
    pub name: String,
    pub status: String,
    pub cpu_pct: Option<f32>,
    pub mem_pct: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollectorRow {
    pub id: CollectorId,
    pub host_id: HostId,
    pub created_ms: i64,
    pub last_seen_ms: Option<i64>,
    pub version: Option<String>,
    pub cipher: Option<String>,
    pub dial_addr: Option<String>,
    pub peer_fingerprint: Option<Fingerprint>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SourceRow {
    pub id: SourceId,
    pub info: SourceInfo,
}

/// A container source that now runs another image than the one stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageUpdate {
    pub source: SourceId,
    pub name: String,
    pub old: ImageInfo,
    pub new: ImageInfo,
}

/// How [`Store::upsert_sources_detect`] treats a changed image.
pub struct Detect<'a> {
    /// Time of the change.
    pub now_ms: i64,
    /// How many more image changes of this host may be announced.
    pub budget: usize,
    /// Asked while the store is locked: false means the caller's data is
    /// outdated, and nothing is written.
    pub current: &'a (dyn Fn() -> bool + Sync),
}

impl Default for Detect<'_> {
    fn default() -> Self {
        Detect {
            now_ms: 0,
            budget: usize::MAX,
            current: &|| true,
        }
    }
}

/// A source changing its image again sooner than this is not a new update.
pub const IMAGE_SETTLE_MS: i64 = 60_000;

/// Result of [`Store::upsert_sources_detect`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Upserted {
    /// `(key, id)` per input source.
    pub ids: Vec<(String, SourceId)>,
    /// Changed images to announce.
    pub updates: Vec<ImageUpdate>,
    /// Changes charged to the budget.
    pub spent: usize,
    /// Changes over the budget, never to be reported.
    pub overflow: usize,
}

/// A source whose image differs from the one last reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingUpdate {
    pub host: HostId,
    pub host_name: String,
    pub source: SourceId,
    pub name: String,
    pub from: ImageInfo,
    pub to: ImageInfo,
    pub changed_ms: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StoredLine {
    pub id: i64,
    pub source_id: SourceId,
    pub ts_ms: i64,
    pub level: Level,
    pub stream: Stream,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HostSample {
    pub ts_ms: i64,
    pub cpu_pct: f32,
    pub mem_pct: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SourceSample {
    pub ts_ms: i64,
    pub cpu_pct: f32,
    pub cpu_docker_pct: f32,
    pub mem_pct: f32,
}

#[derive(Clone, Debug, PartialEq)]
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
#[derive(Clone, Debug, Default, PartialEq)]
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

impl ApiTokenRow {
    /// True while the token is neither revoked nor expired at `now`.
    pub fn usable_at(&self, now: i64) -> bool {
        !self.revoked && self.expires_ms.is_none_or(|e| now < e)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRow {
    pub id_hash: [u8; 32],
    pub csrf: String,
    pub created_ms: i64,
    pub expires_ms: i64,
    pub last_seen_ms: i64,
    /// Signed in with a temporary password: only changing it is allowed.
    pub must_change: bool,
}

#[derive(Clone, PartialEq, Eq)]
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

/// Outcome of [`Store::detach_host_collectors`].
#[derive(Debug, PartialEq, Eq)]
pub enum HostDetach {
    /// The host's collectors are deleted; these were their ids.
    Detached(Vec<CollectorId>),
    /// Proxmox still lists the guest; nothing was changed.
    ReportedByProxmox,
}

/// What [`Store::disconnect_proxmox`] did to the hosts.
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct ProxmoxDisconnect {
    /// Guest hosts without a collector, deleted.
    pub hosts_removed: u64,
    /// Guest hosts with a collector, kept as standalone hosts.
    pub hosts_detached: u64,
}

pub trait Store: Send + Sync {
    // Hosts
    /// Inserts or updates the guests by `(node, vmid)`; returns how many
    /// hosts were created.
    fn upsert_proxmox_guests(&self, guests: &[ProxmoxGuest]) -> Result<u64>;
    /// Sets status `removed` on Proxmox-linked hosts whose `(node, vmid)` is
    /// not in `present` (the result of a successful poll). Returns how many
    /// hosts changed.
    fn mark_missing_guests_removed(&self, present: &[(String, u32)]) -> Result<u64>;
    fn create_standalone_host(&self, name: &str) -> Result<HostId>;
    fn list_hosts(&self) -> Result<Vec<HostRow>>;
    /// First half of a host removal: deletes its collectors in one
    /// transaction, so their tokens die at once. The caller should then
    /// disconnect them and call [`Store::purge_host`]. With
    /// `refuse_reported`, a guest Proxmox still lists (node and vmid set,
    /// status not `removed`) is left alone. `NotFound` if there is no such
    /// host.
    fn detach_host_collectors(&self, id: &HostId, refuse_reported: bool) -> Result<HostDetach>;
    /// Second half of a host removal: prunes log lines in batches, then
    /// deletes the host and its rows in one transaction. A failed call can
    /// be repeated. Returns the collectors enrolled since the first half,
    /// which the caller must disconnect too.
    fn purge_host(&self, id: &HostId) -> Result<Vec<CollectorId>>;
    /// Deletes the settings `setting_keys`, every Proxmox metric and every
    /// Proxmox guest host without a collector. Guest hosts with a collector
    /// become standalone hosts. Safe to repeat.
    fn disconnect_proxmox(&self, setting_keys: &[&str]) -> Result<ProxmoxDisconnect>;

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
    /// Sets both link columns. `NotFound` when the collector does not exist;
    /// `AlreadyExists` when another collector has that address.
    fn set_collector_link(
        &self,
        id: &CollectorId,
        dial_addr: Option<&str>,
        peer_fingerprint: Option<&Fingerprint>,
    ) -> Result<()>;
    /// Stores `fp` only if no fingerprint is stored. True when the stored value
    /// equals `fp` afterwards. `NotFound` when the collector does not exist.
    fn pin_collector_peer(&self, id: &CollectorId, fp: &Fingerprint) -> Result<bool>;
    /// Deletes the collector only; its host, sources and logs stay.
    fn delete_collector(&self, id: &CollectorId) -> Result<()>;

    // Sources
    /// Returns `(key, id)` per input source. Ids are stable per (host, key).
    fn upsert_sources(
        &self,
        host: &HostId,
        sources: &[SourceInfo],
    ) -> Result<Vec<(String, SourceId)>> {
        Ok(self
            .upsert_sources_detect(host, sources, &Detect::default())?
            .ids)
    }
    /// Like [`upsert_sources`](Self::upsert_sources), also naming the sources
    /// whose stored image id differs from the new one. A source without a
    /// stored image is never an update, and one reported without an image
    /// keeps the stored one.
    ///
    /// A change leaves the source pending (see
    /// [`pending_updates`](Self::pending_updates)) unless it comes within
    /// [`IMAGE_SETTLE_MS`] of the previous one or is over the budget, and
    /// the source was not pending already. Every change is charged to the
    /// budget; only those within it and not that quick are in
    /// [`Upserted::updates`].
    fn upsert_sources_detect(
        &self,
        host: &HostId,
        sources: &[SourceInfo],
        detect: &Detect<'_>,
    ) -> Result<Upserted>;
    /// The pending updates of `host`, or of every host.
    fn pending_updates(&self, host: Option<&HostId>) -> Result<Vec<PendingUpdate>>;
    /// Records the images the owner need not hear of again.
    fn mark_notified(&self, images: &[(SourceId, ImageInfo)]) -> Result<()>;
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
    /// Sets the admin's password hash and replaces every session with `new`,
    /// all or nothing. False, changing nothing, if session `old` is gone.
    fn change_admin_password(
        &self,
        password_hash: &str,
        old: &[u8; 32],
        new: &SessionRow,
    ) -> Result<bool>;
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
    crate::run_blocking("blocking store task", move || f(store.as_ref())).await
}
