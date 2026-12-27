//! SQLite implementation of [`Store`]. One connection behind a mutex; all SQL
//! uses bound parameters.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use crate::auth::scope::Scope;
use crate::now_ms;
use loghub_proto::{
    ContainerMetrics, HostMetrics, ImageInfo, Level, LogLine, SourceInfo, SourceKind, SourceState,
    Stream,
};
use loghub_tls::Fingerprint;
use rusqlite::{Connection, ErrorCode, OptionalExtension, Row, params};

use super::{
    AdminRow, ApiTokenRow, CollectorId, CollectorRow, Detect, GuestKind, HostDetach, HostId,
    HostRow, HostSample, IMAGE_SETTLE_MS, ImageUpdate, LatestMetrics, LogQuery, Origin,
    PendingUpdate, PerOrigin, ProxmoxDisconnect, ProxmoxGuest, Result, SessionRow, SourceId,
    SourceRow, SourceSample, Store, StoreError, StoredLine, Upserted,
};

/// Index + 1 is the `user_version` after applying the entry.
pub(super) const MIGRATIONS: &[&str] = &[
    include_str!("migrations/001_init.sql"),
    include_str!("migrations/002_log_retention.sql"),
    include_str!("migrations/003_api_tokens.sql"),
    include_str!("migrations/004_collector_link.sql"),
    include_str!("migrations/005_session_must_change.sql"),
    include_str!("migrations/006_source_image.sql"),
];
/// Rows deleted per statement by `prune_logs_before`, so the connection
/// lock is released between batches and ingest keeps flowing.
const PRUNE_BATCH: i64 = 5000;

pub struct SqliteStore {
    conn: Mutex<Connection>,
}

impl SqliteStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;",
        )?;
        migrate(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn api_token_where(
        &self,
        cond: &'static str,
        params: impl rusqlite::Params,
    ) -> Result<Option<ApiTokenRow>> {
        let raw = self
            .conn()
            .query_row(
                &format!("{API_TOKEN_SELECT} WHERE {cond}"),
                params,
                api_token_raw,
            )
            .optional()?;
        raw.map(api_token_row).transpose()
    }

    pub fn user_version(&self) -> Result<u32> {
        Ok(self_version(&self.conn())?)
    }

    /// Row count of `table` (a fixed name from a test).
    #[cfg(test)]
    pub(crate) fn count_rows(&self, table: &str) -> i64 {
        self.conn()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    /// `EXPLAIN QUERY PLAN` detail lines of `sql` bound to `args`.
    #[cfg(test)]
    pub(crate) fn query_plan(&self, sql: &str, args: impl rusqlite::Params) -> Vec<String> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        st.query_map(args, |r| r.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// Deletes the log lines of every source of `host` in batches of
    /// `PRUNE_BATCH`, releasing the connection lock between batches.
    fn prune_host_lines(&self, host: &str) -> Result<u64> {
        let mut total = 0u64;
        loop {
            let n = self
                .conn()
                .execute(HOST_LINES_BATCH_SQL, params![host, PRUNE_BATCH])?;
            total += n as u64;
            if (n as i64) < PRUNE_BATCH {
                return Ok(total);
            }
        }
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Error lines per source since `?1`. The planner otherwise prefers
/// idx_log_lines_source_id for the GROUP BY and scans the whole table; the
/// time index bounds the scan to the window.
pub(crate) const ERROR_COUNTS_SQL: &str =
    "SELECT source_id, COUNT(*) FROM log_lines INDEXED BY idx_log_lines_ts
     WHERE ts_ms >= ?1 AND level <= ?2 GROUP BY source_id";

/// One batch of `prune_host_lines`: `?1` host id, `?2` batch size.
pub(crate) const HOST_LINES_BATCH_SQL: &str = "DELETE FROM log_lines WHERE id IN
       (SELECT id FROM log_lines
        WHERE source_id IN (SELECT id FROM sources WHERE host_id = ?1)
        LIMIT ?2)";

fn insert_session(conn: &Connection, s: &SessionRow) -> Result<()> {
    conn.execute(
        "INSERT INTO sessions
             (id_hash, csrf, created_ms, expires_ms, last_seen_ms, must_change)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            s.id_hash.as_slice(),
            s.csrf,
            s.created_ms,
            s.expires_ms,
            s.last_seen_ms,
            s.must_change
        ],
    )
    .map_err(map_unique)?;
    Ok(())
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let current = self_version(conn)? as usize;
    if current > MIGRATIONS.len() {
        return Err(StoreError::Newer {
            found: current,
            supported: MIGRATIONS.len(),
        });
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.execute_batch(&format!("PRAGMA user_version = {}", i + 1))?;
        tx.commit()?;
    }
    Ok(())
}

/// The stored image columns; `None` without an id.
fn image_row(
    reference: Option<String>,
    id: Option<String>,
    version: Option<String>,
) -> Option<ImageInfo> {
    let id = id?;
    Some(ImageInfo {
        reference: reference.unwrap_or_else(|| id.clone()),
        id,
        version,
    })
}

/// Stores the image a source was reported with. The `notified_*` columns
/// keep the image the next message starts from.
fn record_image(
    conn: &Connection,
    source: SourceId,
    name: &str,
    new: &ImageInfo,
    detect: &Detect<'_>,
    out: &mut Upserted,
) -> Result<()> {
    let (old, notified, changed): (Option<ImageInfo>, Option<String>, Option<i64>) = conn
        .query_row(
            "SELECT image_ref, image_id, image_version, notified_image_id, image_changed_ms
             FROM sources WHERE id = ?1",
            params![source.0],
            |r| {
                Ok((
                    image_row(r.get(0)?, r.get(1)?, r.get(2)?),
                    r.get(3)?,
                    r.get(4)?,
                ))
            },
        )?;
    let same = old.as_ref().is_some_and(|old| old.id == new.id);
    let version = match &old {
        // A failed label lookup must not erase a known version.
        Some(old) if same => new.version.clone().or_else(|| old.version.clone()),
        _ => new.version.clone(),
    };
    if same
        && old
            .as_ref()
            .is_some_and(|o| o.reference == new.reference && o.version == version)
    {
        return Ok(());
    }
    let pending = old
        .as_ref()
        .is_some_and(|old| notified.as_deref() != Some(&old.id));
    // Nothing to report on first sight or for the same image.
    let changed_now = old.is_some() && !same;
    let recent =
        changed.is_some_and(|at| (0..IMAGE_SETTLE_MS).contains(&detect.now_ms.saturating_sub(at)));
    let over = out.spent >= detect.budget;
    let absorbed = changed_now && !pending && (recent || over);
    // Whether the next message starts from this very image.
    let settle = old.is_none() || absorbed || notified.as_deref() == Some(new.id.as_str());
    conn.execute(
        "UPDATE sources SET image_ref = ?2, image_id = ?3, image_version = ?4,
           image_changed_ms = COALESCE(?5, image_changed_ms),
           notified_image_ref = CASE WHEN ?6 THEN ?2 ELSE notified_image_ref END,
           notified_image_id = CASE WHEN ?6 THEN ?3 ELSE notified_image_id END,
           notified_image_version = CASE WHEN ?6 THEN ?4 ELSE notified_image_version END
         WHERE id = ?1",
        params![
            source.0,
            new.reference,
            new.id,
            version,
            changed_now.then_some(detect.now_ms),
            settle
        ],
    )?;
    match old {
        // Every change is charged, or a source kept pending could change for
        // free. A quick or over-budget one is stored but not announced, so it
        // does not restart the quiet time.
        Some(old) if changed_now && !absorbed => {
            if !over {
                out.spent += 1;
                if !recent {
                    out.updates.push(ImageUpdate {
                        source,
                        name: name.to_owned(),
                        old,
                        new: new.clone(),
                    });
                }
            }
        }
        _ => out.overflow += usize::from(absorbed && !recent),
    }
    Ok(())
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Map unique/primary-key violations to `AlreadyExists`.
fn map_unique(e: rusqlite::Error) -> StoreError {
    if let rusqlite::Error::SqliteFailure(f, _) = &e
        && f.code == ErrorCode::ConstraintViolation
        && matches!(
            f.extended_code,
            rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE | rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY
        )
    {
        return StoreError::AlreadyExists;
    }
    StoreError::Sqlite(e)
}

/// Map a foreign-key violation (the parent row is gone) to `NotFound`.
fn map_fk(e: rusqlite::Error) -> StoreError {
    if let rusqlite::Error::SqliteFailure(f, _) = &e
        && f.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY
    {
        return StoreError::NotFound;
    }
    StoreError::Sqlite(e)
}

fn enum_str<T: serde::Serialize>(v: &T) -> Result<String> {
    match serde_json::to_value(v)? {
        serde_json::Value::String(s) => Ok(s),
        other => Err(StoreError::Corrupt(format!("enum not a string: {other}"))),
    }
}

fn enum_from<T: serde::de::DeserializeOwned>(s: String) -> Result<T> {
    Ok(serde_json::from_value(serde_json::Value::String(s))?)
}

/// Escapes `%`, `_` and `\` for `LIKE ? ESCAPE '\'`.
fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn level_to_int(l: Level) -> i64 {
    match l {
        Level::Error => 0,
        Level::Warn => 1,
        Level::Info => 2,
        Level::Debug => 3,
        Level::Unknown => 4,
    }
}

fn level_from_int(i: i64) -> Result<Level> {
    Ok(match i {
        0 => Level::Error,
        1 => Level::Warn,
        2 => Level::Info,
        3 => Level::Debug,
        4 => Level::Unknown,
        _ => return Err(StoreError::Corrupt(format!("bad level {i}"))),
    })
}

fn stream_to_int(s: Stream) -> i64 {
    match s {
        Stream::Stdout => 0,
        Stream::Stderr => 1,
        Stream::Journal => 2,
        Stream::File => 3,
    }
}

fn stream_from_int(i: i64) -> Result<Stream> {
    Ok(match i {
        0 => Stream::Stdout,
        1 => Stream::Stderr,
        2 => Stream::Journal,
        3 => Stream::File,
        _ => return Err(StoreError::Corrupt(format!("bad stream {i}"))),
    })
}

fn origin_to_int(o: Origin) -> i64 {
    match o {
        Origin::Collector => 0,
        Origin::Proxmox => 1,
    }
}

type LineRaw = (i64, i64, i64, i64, i64, String);

fn line_raw(r: &Row<'_>) -> rusqlite::Result<LineRaw> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
    ))
}

fn stored_line((id, sid, ts_ms, level, stream, text): LineRaw) -> Result<StoredLine> {
    Ok(StoredLine {
        id,
        source_id: SourceId(sid),
        ts_ms,
        level: level_from_int(level)?,
        stream: stream_from_int(stream)?,
        text,
    })
}

/// A write that matched no row means the id does not exist.
fn require_row(n: usize) -> Result<()> {
    if n == 0 {
        Err(StoreError::NotFound)
    } else {
        Ok(())
    }
}

/// Origin 0 is the collector; every other value is Proxmox.
fn set_origin<T>(e: &mut PerOrigin<T>, origin: i64, s: T) {
    if origin == 0 {
        e.collector = Some(s)
    } else {
        e.proxmox = Some(s)
    }
}

fn host_row(r: &Row<'_>) -> rusqlite::Result<HostRow> {
    Ok(HostRow {
        id: HostId(r.get(0)?),
        name: r.get(1)?,
        kind: r.get(2)?,
        proxmox_node: r.get(3)?,
        proxmox_vmid: r.get(4)?,
        status: r.get(5)?,
        color_tag: r.get(6)?,
    })
}

const COLLECTOR_COLS: &str =
    "id, host_id, created_ms, last_seen_ms, version, cipher, dial_addr, peer_fingerprint";

fn collector_row(r: &Row<'_>) -> rusqlite::Result<CollectorRow> {
    Ok(CollectorRow {
        id: CollectorId(r.get(0)?),
        host_id: HostId(r.get(1)?),
        created_ms: r.get(2)?,
        last_seen_ms: r.get(3)?,
        version: r.get(4)?,
        cipher: r.get(5)?,
        dial_addr: r.get(6)?,
        peer_fingerprint: r
            .get::<_, Option<String>>(7)?
            .map(|s| {
                s.parse().map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        7,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })
            })
            .transpose()?,
    })
}

struct RawSource {
    image: Option<ImageInfo>,
    id: i64,
    key: String,
    name: String,
    kind: String,
    stack: Option<String>,
    logs_available: bool,
    unavailable_reason: Option<String>,
    state: String,
}

#[allow(clippy::too_many_arguments)]
fn upsert_latest(
    tx: &rusqlite::Transaction<'_>,
    owner_kind: &str,
    owner_id: &str,
    origin: Origin,
    ts_ms: i64,
    cpu: f32,
    mem: f32,
    cpu_docker: Option<f32>,
) -> rusqlite::Result<()> {
    // Ignore out-of-order samples older than what is stored.
    tx.execute(
        "INSERT INTO metric_latest (owner_kind, owner_id, origin, ts_ms, cpu_pct, mem_pct, cpu_docker_pct)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (owner_kind, owner_id, origin) DO UPDATE SET
           ts_ms = excluded.ts_ms, cpu_pct = excluded.cpu_pct,
           mem_pct = excluded.mem_pct, cpu_docker_pct = excluded.cpu_docker_pct
         WHERE excluded.ts_ms >= metric_latest.ts_ms",
        params![
            owner_kind,
            owner_id,
            origin_to_int(origin),
            ts_ms,
            f64::from(cpu),
            f64::from(mem),
            cpu_docker.map(f64::from)
        ],
    )?;
    Ok(())
}

/// Ids of the collectors of `host`.
fn host_collectors(conn: &Connection, host: &str) -> rusqlite::Result<Vec<CollectorId>> {
    let mut st = conn.prepare("SELECT id FROM collectors WHERE host_id = ?1")?;
    st.query_map(params![host], |r| Ok(CollectorId(r.get(0)?)))?
        .collect()
}

/// Deletes `host` and every row that belongs to it, children first. Returns
/// the collectors it had.
fn delete_host_rows(tx: &rusqlite::Transaction, host: &str) -> rusqlite::Result<Vec<CollectorId>> {
    let collectors = host_collectors(tx, host)?;
    for sql in [
        "DELETE FROM metric_latest WHERE owner_kind = 'source' AND owner_id IN
           (SELECT CAST(id AS TEXT) FROM sources WHERE host_id = ?1)",
        "DELETE FROM metric_samples WHERE owner_kind = 'source' AND owner_id IN
           (SELECT CAST(id AS TEXT) FROM sources WHERE host_id = ?1)",
        "DELETE FROM metric_latest WHERE owner_kind = 'host' AND owner_id = ?1",
        "DELETE FROM metric_samples WHERE owner_kind = 'host' AND owner_id = ?1",
        "DELETE FROM log_lines WHERE source_id IN (SELECT id FROM sources WHERE host_id = ?1)",
        "DELETE FROM sources WHERE host_id = ?1",
        "DELETE FROM collectors WHERE host_id = ?1",
        "DELETE FROM hosts WHERE id = ?1",
    ] {
        tx.execute(sql, params![host])?;
    }
    Ok(collectors)
}

/// Proxmox guest hosts without a collector.
const COLLECTORLESS_GUESTS_SQL: &str = "SELECT id FROM hosts h WHERE proxmox_node IS NOT NULL
     AND NOT EXISTS (SELECT 1 FROM collectors c WHERE c.host_id = h.id)";

fn collectorless_guests(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut st = conn.prepare(COLLECTORLESS_GUESTS_SQL)?;
    st.query_map([], |r| r.get(0))?.collect()
}

impl Store for SqliteStore {
    fn upsert_proxmox_guests(&self, guests: &[ProxmoxGuest]) -> Result<u64> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut created = 0;
        for g in guests {
            let kind = match g.kind {
                GuestKind::Qemu => "qemu",
                GuestKind::Lxc => "lxc",
            };
            let fresh = new_id();
            // An update keeps the old id, so a returned id equal to ours
            // means the row is new.
            let id: String = tx.query_row(
                "INSERT INTO hosts (id, name, kind, proxmox_node, proxmox_vmid, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (proxmox_node, proxmox_vmid) DO UPDATE SET
                   name = excluded.name, kind = excluded.kind, status = excluded.status
                 RETURNING id",
                params![fresh, g.name, kind, g.node, g.vmid, g.status],
                |r| r.get(0),
            )?;
            created += u64::from(id == fresh);
        }
        tx.commit()?;
        Ok(created)
    }

    fn detach_host_collectors(&self, id: &HostId, refuse_reported: bool) -> Result<HostDetach> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let (node, vmid, status): (Option<String>, Option<i64>, String) = tx
            .query_row(
                "SELECT proxmox_node, proxmox_vmid, status FROM hosts WHERE id = ?1",
                params![id.0],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or(StoreError::NotFound)?;
        if refuse_reported && node.is_some() && vmid.is_some() && status != "removed" {
            return Ok(HostDetach::ReportedByProxmox);
        }
        let collectors = host_collectors(&tx, &id.0)?;
        tx.execute("DELETE FROM collectors WHERE host_id = ?1", params![id.0])?;
        tx.commit()?;
        Ok(HostDetach::Detached(collectors))
    }

    fn purge_host(&self, id: &HostId) -> Result<Vec<CollectorId>> {
        // The bulk of the data, without holding the lock throughout.
        self.prune_host_lines(&id.0)?;
        // The rest in one transaction.
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let late = delete_host_rows(&tx, &id.0)?;
        tx.commit()?;
        Ok(late)
    }

    fn disconnect_proxmox(&self, setting_keys: &[&str]) -> Result<ProxmoxDisconnect> {
        // Bulk log deletion first, outside the transaction. Accepted narrow
        // race: a candidate that gains a collector before the transaction
        // keeps its host but has lost its logs.
        let candidates = collectorless_guests(&self.conn())?;
        for host in &candidates {
            self.prune_host_lines(host)?;
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for key in setting_keys {
            tx.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
        }
        // Read again: a collector may have been enrolled meanwhile.
        let guests = collectorless_guests(&tx)?;
        for host in &guests {
            delete_host_rows(&tx, host)?;
        }
        let proxmox = origin_to_int(Origin::Proxmox);
        tx.execute(
            "DELETE FROM metric_latest WHERE origin = ?1",
            params![proxmox],
        )?;
        tx.execute(
            "DELETE FROM metric_samples WHERE origin = ?1",
            params![proxmox],
        )?;
        let detached = tx.execute(
            "UPDATE hosts SET kind = 'standalone', proxmox_node = NULL, proxmox_vmid = NULL,
               status = 'unknown' WHERE proxmox_node IS NOT NULL",
            [],
        )?;
        tx.commit()?;
        Ok(ProxmoxDisconnect {
            hosts_removed: guests.len() as u64,
            hosts_detached: detached as u64,
        })
    }

    fn create_standalone_host(&self, name: &str) -> Result<HostId> {
        let id = new_id();
        self.conn().execute(
            "INSERT INTO hosts (id, name, kind) VALUES (?1, ?2, 'standalone')",
            params![id, name],
        )?;
        Ok(HostId(id))
    }

    fn list_hosts(&self) -> Result<Vec<HostRow>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT id, name, kind, proxmox_node, proxmox_vmid, status, color_tag
             FROM hosts ORDER BY name, id",
        )?;
        let rows = st
            .query_map([], host_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    fn create_collector(&self, host: &HostId, token_hash: &[u8; 32]) -> Result<CollectorId> {
        let id = new_id();
        self.conn()
            .execute(
                "INSERT INTO collectors (id, host_id, token_hash, created_ms) VALUES (?1, ?2, ?3, ?4)",
                params![id, host.0, token_hash.as_slice(), now_ms()],
            )
            .map_err(|e| match map_fk(e) {
                StoreError::Sqlite(e) => map_unique(e),
                other => other,
            })?;
        Ok(CollectorId(id))
    }

    fn collector_by_token(&self, hash: &[u8; 32]) -> Result<Option<CollectorRow>> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {COLLECTOR_COLS} FROM collectors WHERE token_hash = ?1"),
                params![hash.as_slice()],
                collector_row,
            )
            .optional()?)
    }

    fn touch_collector(
        &self,
        id: &CollectorId,
        version: &str,
        cipher: &str,
        ts_ms: i64,
    ) -> Result<()> {
        let n = self.conn().execute(
            "UPDATE collectors SET version = ?2, cipher = ?3, last_seen_ms = ?4 WHERE id = ?1",
            params![id.0, version, cipher, ts_ms],
        )?;
        require_row(n)
    }

    fn list_collectors(&self) -> Result<Vec<CollectorRow>> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {COLLECTOR_COLS} FROM collectors ORDER BY created_ms, id"
        ))?;
        let rows = st
            .query_map([], collector_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    fn set_collector_link(
        &self,
        id: &CollectorId,
        dial_addr: Option<&str>,
        peer_fingerprint: Option<&Fingerprint>,
    ) -> Result<()> {
        let n = self
            .conn()
            .execute(
                "UPDATE collectors SET dial_addr = ?2, peer_fingerprint = ?3 WHERE id = ?1",
                params![id.0, dial_addr, peer_fingerprint.map(|f| f.to_string())],
            )
            .map_err(map_unique)?;
        require_row(n)
    }

    fn pin_collector_peer(&self, id: &CollectorId, fp: &Fingerprint) -> Result<bool> {
        let fp = fp.to_string();
        let conn = self.conn();
        let n = conn.execute(
            "UPDATE collectors SET peer_fingerprint = ?2 WHERE id = ?1 AND peer_fingerprint IS NULL",
            params![id.0, fp],
        )?;
        if n == 1 {
            return Ok(true);
        }
        let stored: Option<Option<String>> = conn
            .query_row(
                "SELECT peer_fingerprint FROM collectors WHERE id = ?1",
                params![id.0],
                |r| r.get(0),
            )
            .optional()?;
        match stored {
            None => Err(StoreError::NotFound),
            Some(s) => Ok(s.as_deref() == Some(fp.as_str())),
        }
    }

    fn delete_collector(&self, id: &CollectorId) -> Result<()> {
        let n = self
            .conn()
            .execute("DELETE FROM collectors WHERE id = ?1", params![id.0])?;
        require_row(n)
    }

    fn upsert_sources_detect(
        &self,
        host: &HostId,
        sources: &[SourceInfo],
        detect: &Detect<'_>,
    ) -> Result<Upserted> {
        let mut conn = self.conn();
        if !(detect.current)() {
            return Ok(Upserted::default());
        }
        let tx = conn.transaction()?;
        let mut out = Upserted::default();
        for s in sources {
            let id: i64 = tx.query_row(
                "INSERT INTO sources (host_id, key, name, kind, stack, logs_available, unavailable_reason, state)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (host_id, key) DO UPDATE SET
                   name = excluded.name, stack = excluded.stack, state = excluded.state,
                   logs_available = excluded.logs_available,
                   unavailable_reason = excluded.unavailable_reason
                 RETURNING id",
                params![
                    host.0,
                    s.key,
                    s.name,
                    enum_str(&s.kind)?,
                    s.stack,
                    s.logs_available,
                    s.unavailable_reason,
                    enum_str(&s.state)?
                ],
                |r| r.get(0),
            )
            .map_err(map_fk)?;
            let id = SourceId(id);
            out.ids.push((s.key.clone(), id));
            if let Some(new) = &s.image {
                record_image(&tx, id, &s.name, new, detect, &mut out)?;
            }
        }
        tx.commit()?;
        Ok(out)
    }

    fn pending_updates(&self, host: Option<&HostId>) -> Result<Vec<PendingUpdate>> {
        let conn = self.conn();
        // Naming the host lets the partial index `sources_pending` find it.
        let of_host = if host.is_some() {
            "AND s.host_id = ?1"
        } else {
            ""
        };
        let mut st = conn.prepare(&format!(
            "SELECT s.host_id, h.name, s.id, s.name,
                    s.notified_image_ref, s.notified_image_id, s.notified_image_version,
                    s.image_ref, s.image_id, s.image_version, s.image_changed_ms
             FROM sources s JOIN hosts h ON h.id = s.host_id
             WHERE s.image_id <> s.notified_image_id {of_host}
             ORDER BY s.name, s.id"
        ))?;
        let rows = st
            .query_map(
                rusqlite::params_from_iter(host.map(|h| h.0.as_str())),
                |r| {
                    let from = image_row(r.get(4)?, r.get(5)?, r.get(6)?);
                    let to = image_row(r.get(7)?, r.get(8)?, r.get(9)?);
                    let changed: Option<i64> = r.get(10)?;
                    Ok(match (from, to) {
                        (Some(from), Some(to)) => Some(PendingUpdate {
                            host: HostId(r.get(0)?),
                            host_name: r.get(1)?,
                            source: SourceId(r.get(2)?),
                            name: r.get(3)?,
                            from,
                            to,
                            changed_ms: changed.unwrap_or(0),
                        }),
                        _ => None,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows.into_iter().flatten().collect())
    }

    fn mark_notified(&self, images: &[(SourceId, ImageInfo)]) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for (source, image) in images {
            tx.execute(
                "UPDATE sources SET notified_image_ref = ?2, notified_image_id = ?3,
                   notified_image_version = ?4 WHERE id = ?1",
                params![source.0, image.reference, image.id, image.version],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn source_exists(&self, id: SourceId) -> Result<bool> {
        Ok(self.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM sources WHERE id = ?1)",
            params![id.0],
            |r| r.get(0),
        )?)
    }

    fn list_sources(&self, host: &HostId) -> Result<Vec<SourceRow>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT id, key, name, kind, stack, logs_available, unavailable_reason, state,
                    image_ref, image_id, image_version
             FROM sources WHERE host_id = ?1 ORDER BY id",
        )?;
        let raw: Vec<RawSource> = st
            .query_map(params![host.0], |r| {
                Ok(RawSource {
                    id: r.get(0)?,
                    key: r.get(1)?,
                    name: r.get(2)?,
                    kind: r.get(3)?,
                    stack: r.get(4)?,
                    logs_available: r.get(5)?,
                    unavailable_reason: r.get(6)?,
                    state: r.get(7)?,
                    image: image_row(r.get(8)?, r.get(9)?, r.get(10)?),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        raw.into_iter()
            .map(|r| {
                Ok(SourceRow {
                    id: SourceId(r.id),
                    info: SourceInfo {
                        key: r.key,
                        name: r.name,
                        kind: enum_from::<SourceKind>(r.kind)?,
                        stack: r.stack,
                        logs_available: r.logs_available,
                        unavailable_reason: r.unavailable_reason,
                        state: enum_from::<SourceState>(r.state)?,
                        image: r.image,
                    },
                })
            })
            .collect()
    }

    fn insert_lines(&self, lines: &[(SourceId, LogLine)]) -> Result<Vec<i64>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut ids = Vec::with_capacity(lines.len());
        {
            let mut st = tx.prepare(
                "INSERT INTO log_lines (source_id, ts_ms, level, stream, text)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (sid, l) in lines {
                st.execute(params![
                    sid.0,
                    l.ts_ms,
                    level_to_int(l.level),
                    stream_to_int(l.stream),
                    l.text
                ])
                .map_err(map_fk)?;
                ids.push(tx.last_insert_rowid());
            }
        }
        tx.commit()?;
        Ok(ids)
    }

    fn logs_before(
        &self,
        source: SourceId,
        before: Option<i64>,
        limit: u32,
    ) -> Result<Vec<StoredLine>> {
        let rows = self.query_logs(&LogQuery {
            sources: Some(vec![source]),
            before_id: before,
            limit,
            ..Default::default()
        })?;
        Ok(rows.into_iter().map(|(_, l)| l).collect())
    }

    fn query_logs(&self, q: &LogQuery) -> Result<Vec<(SourceId, StoredLine)>> {
        use rusqlite::types::Value;
        let mut conds: Vec<String> = Vec::new();
        let mut args: Vec<Value> = Vec::new();
        if let Some(sources) = &q.sources {
            if sources.is_empty() {
                return Ok(Vec::new());
            }
            let marks = vec!["?"; sources.len()].join(",");
            conds.push(format!("source_id IN ({marks})"));
            args.extend(sources.iter().map(|s| Value::Integer(s.0)));
        }
        if let Some(v) = q.since_ms {
            conds.push("ts_ms >= ?".into());
            args.push(Value::Integer(v));
        }
        if let Some(v) = q.until_ms {
            conds.push("ts_ms <= ?".into());
            args.push(Value::Integer(v));
        }
        if let Some(v) = q.before_id {
            conds.push("id < ?".into());
            args.push(Value::Integer(v));
        }
        if let Some(l) = q.min_level {
            // Stored ints rise with decreasing severity; `unknown` is the top.
            conds.push("level <= ?".into());
            args.push(Value::Integer(level_to_int(l)));
            if l != Level::Unknown {
                conds.push("level < ?".into());
                args.push(Value::Integer(level_to_int(Level::Unknown)));
            }
        }
        if let Some(text) = &q.q {
            conds.push("text LIKE ? ESCAPE '\\'".into());
            args.push(Value::Text(format!("%{}%", escape_like(text))));
        }
        let wher = if conds.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", conds.join(" AND "))
        };
        args.push(Value::Integer(i64::from(q.limit)));
        let sql = format!(
            "SELECT id, source_id, ts_ms, level, stream, text FROM log_lines
             {wher} ORDER BY id DESC LIMIT ?"
        );
        let conn = self.conn();
        let mut st = conn.prepare(&sql)?;
        let raw: Vec<LineRaw> = st
            .query_map(rusqlite::params_from_iter(args), line_raw)?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = raw
            .into_iter()
            .map(|raw| stored_line(raw).map(|l| (l.source_id, l)))
            .collect::<Result<Vec<_>>>()?;
        out.reverse();
        Ok(out)
    }

    fn error_counts_since(&self, since_ms: i64) -> Result<HashMap<SourceId, u32>> {
        let conn = self.conn();
        let mut st = conn.prepare(ERROR_COUNTS_SQL)?;
        let rows = st.query_map(params![since_ms, level_to_int(Level::Error)], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (id, n) = row?;
            out.insert(SourceId(id), u32::try_from(n).unwrap_or(u32::MAX));
        }
        Ok(out)
    }

    fn prune_logs_before(&self, cutoff_ms: i64) -> Result<u64> {
        let mut total = 0u64;
        loop {
            let n = self.conn().execute(
                "DELETE FROM log_lines WHERE id IN
                   (SELECT id FROM log_lines WHERE ts_ms < ?1 LIMIT ?2)",
                params![cutoff_ms, PRUNE_BATCH],
            )?;
            total += n as u64;
            if (n as i64) < PRUNE_BATCH {
                return Ok(total);
            }
        }
    }

    fn mark_missing_guests_removed(&self, present: &[(String, u32)]) -> Result<u64> {
        let present: std::collections::HashSet<(&str, u32)> =
            present.iter().map(|(n, v)| (n.as_str(), *v)).collect();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let linked: Vec<(String, String, u32)> = {
            let mut st = tx.prepare(
                "SELECT id, proxmox_node, proxmox_vmid FROM hosts
                 WHERE proxmox_node IS NOT NULL AND proxmox_vmid IS NOT NULL
                   AND status <> 'removed'",
            )?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut n = 0u64;
        for (id, node, vmid) in linked {
            if !present.contains(&(node.as_str(), vmid)) {
                tx.execute(
                    "UPDATE hosts SET status = 'removed' WHERE id = ?1",
                    params![id],
                )?;
                n += 1;
            }
        }
        tx.commit()?;
        Ok(n)
    }

    fn record_metrics(
        &self,
        host: &HostId,
        origin: Origin,
        m: &HostMetrics,
        containers: &[(SourceId, ContainerMetrics)],
    ) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        // metric_latest has no foreign key: check the host here so a late
        // sample cannot resurrect rows of a deleted host.
        let known: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM hosts WHERE id = ?1)",
            params![host.0],
            |r| r.get(0),
        )?;
        if !known {
            return Err(StoreError::NotFound);
        }
        upsert_latest(
            &tx, "host", &host.0, origin, m.ts_ms, m.cpu_pct, m.mem_pct, None,
        )?;
        for (sid, c) in containers {
            let owner = sid.0.to_string();
            upsert_latest(
                &tx,
                "source",
                &owner,
                origin,
                c.ts_ms,
                c.cpu_pct,
                c.mem_pct,
                Some(c.cpu_docker_pct),
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn latest_metrics(&self) -> Result<LatestMetrics> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT owner_kind, owner_id, origin, ts_ms, cpu_pct, mem_pct, cpu_docker_pct
             FROM metric_latest",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, f64>(4)?,
                r.get::<_, f64>(5)?,
                r.get::<_, Option<f64>>(6)?,
            ))
        })?;
        let mut out = LatestMetrics::default();
        for row in rows {
            let (kind, owner, origin, ts_ms, cpu, mem, docker) = row?;
            #[allow(clippy::cast_possible_truncation)]
            let (cpu, mem, docker) = (cpu as f32, mem as f32, docker.map(|d| d as f32));
            match kind.as_str() {
                "host" => {
                    let e: &mut PerOrigin<HostSample> = out.hosts.entry(HostId(owner)).or_default();
                    let s = HostSample {
                        ts_ms,
                        cpu_pct: cpu,
                        mem_pct: mem,
                    };
                    set_origin(e, origin, s);
                }
                "source" => {
                    let id = owner
                        .parse::<i64>()
                        .map_err(|_| StoreError::Corrupt(format!("bad source owner {owner}")))?;
                    let e: &mut PerOrigin<SourceSample> =
                        out.sources.entry(SourceId(id)).or_default();
                    let s = SourceSample {
                        ts_ms,
                        cpu_pct: cpu,
                        cpu_docker_pct: docker.unwrap_or(0.0),
                        mem_pct: mem,
                    };
                    set_origin(e, origin, s);
                }
                other => return Err(StoreError::Corrupt(format!("bad owner_kind {other}"))),
            }
        }
        Ok(out)
    }

    fn get_setting(&self, key: &str) -> Result<Option<serde_json::Value>> {
        let raw: Option<String> = self
            .conn()
            .query_row(
                "SELECT value_json FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        raw.map(|s| serde_json::from_str(&s).map_err(StoreError::from))
            .transpose()
    }

    fn set_setting(&self, key: &str, value: &serde_json::Value) -> Result<()> {
        let json = serde_json::to_string(value)?;
        self.conn().execute(
            "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value_json = excluded.value_json",
            params![key, json],
        )?;
        Ok(())
    }

    fn admin(&self) -> Result<Option<AdminRow>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT username, password_hash FROM admin WHERE id = 1",
                [],
                |r| {
                    Ok(AdminRow {
                        username: r.get(0)?,
                        password_hash: r.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    fn create_admin(&self, username: &str, password_hash: &str) -> Result<()> {
        self.conn()
            .execute(
                "INSERT INTO admin (id, username, password_hash) VALUES (1, ?1, ?2)",
                params![username, password_hash],
            )
            .map_err(map_unique)?;
        Ok(())
    }

    fn change_admin_password(
        &self,
        password_hash: &str,
        old: &[u8; 32],
        new: &SessionRow,
    ) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let live = tx.execute(
            "DELETE FROM sessions WHERE id_hash = ?1",
            params![old.as_slice()],
        )?;
        if live == 0 {
            return Ok(false);
        }
        tx.execute("DELETE FROM sessions", [])?;
        tx.execute(
            "UPDATE admin SET password_hash = ?1 WHERE id = 1",
            params![password_hash],
        )?;
        insert_session(&tx, new)?;
        tx.commit()?;
        Ok(true)
    }

    fn create_session(&self, s: &SessionRow) -> Result<()> {
        insert_session(&self.conn(), s)
    }

    fn session(&self, id_hash: &[u8; 32]) -> Result<Option<SessionRow>> {
        let raw: Option<(Vec<u8>, String, i64, i64, i64, bool)> = self
            .conn()
            .query_row(
                "SELECT id_hash, csrf, created_ms, expires_ms, last_seen_ms, must_change
                 FROM sessions WHERE id_hash = ?1",
                params![id_hash.as_slice()],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?;
        raw.map(
            |(h, csrf, created_ms, expires_ms, last_seen_ms, must_change)| {
                Ok(SessionRow {
                    id_hash: h
                        .try_into()
                        .map_err(|_| StoreError::Corrupt("session id_hash not 32 bytes".into()))?,
                    csrf,
                    created_ms,
                    expires_ms,
                    last_seen_ms,
                    must_change,
                })
            },
        )
        .transpose()
    }

    fn touch_session(&self, id_hash: &[u8; 32], ts_ms: i64, expires_ms: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE sessions SET last_seen_ms = ?2, expires_ms = ?3 WHERE id_hash = ?1",
            params![id_hash.as_slice(), ts_ms, expires_ms],
        )?;
        Ok(())
    }

    fn delete_session(&self, id_hash: &[u8; 32]) -> Result<()> {
        self.conn().execute(
            "DELETE FROM sessions WHERE id_hash = ?1",
            params![id_hash.as_slice()],
        )?;
        Ok(())
    }

    fn create_api_token(
        &self,
        name: &str,
        hash: &[u8; 32],
        scopes: &[Scope],
        expires_ms: Option<i64>,
        now_ms: i64,
    ) -> Result<i64> {
        let scopes = scopes
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let conn = self.conn();
        conn.execute(
            "INSERT INTO api_tokens (name, token_hash, scopes, created_ms, expires_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![name, hash.as_slice(), scopes, now_ms, expires_ms],
        )
        .map_err(map_unique)?;
        Ok(conn.last_insert_rowid())
    }

    fn api_token_by_hash(&self, hash: &[u8; 32]) -> Result<Option<ApiTokenRow>> {
        self.api_token_where("token_hash = ?1", params![hash.as_slice()])
    }

    fn api_token_by_id(&self, id: i64) -> Result<Option<ApiTokenRow>> {
        self.api_token_where("id = ?1", params![id])
    }

    fn list_api_tokens(&self) -> Result<Vec<ApiTokenRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!("{API_TOKEN_SELECT} ORDER BY id"))?;
        let raws = stmt
            .query_map([], api_token_raw)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        raws.into_iter().map(api_token_row).collect()
    }

    fn revoke_api_token(&self, id: i64) -> Result<bool> {
        Ok(self.conn().execute(
            "UPDATE api_tokens SET revoked = 1 WHERE id = ?1 AND revoked = 0",
            params![id],
        )? > 0)
    }

    fn touch_api_token(&self, id: i64, ts_ms: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE api_tokens SET last_used_ms = ?2 WHERE id = ?1",
            params![id, ts_ms],
        )?;
        Ok(())
    }
}

const API_TOKEN_SELECT: &str =
    "SELECT id, name, scopes, created_ms, expires_ms, last_used_ms, revoked FROM api_tokens";

type ApiTokenRaw = (i64, String, String, i64, Option<i64>, Option<i64>, bool);

fn api_token_raw(r: &Row) -> rusqlite::Result<ApiTokenRaw> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
    ))
}

fn api_token_row(raw: ApiTokenRaw) -> Result<ApiTokenRow> {
    let (id, name, scopes, created_ms, expires_ms, last_used_ms, revoked) = raw;
    let scopes = scopes
        .split_whitespace()
        .map(|s| {
            s.parse::<Scope>()
                .map_err(|_| StoreError::Corrupt("unknown api token scope".into()))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(ApiTokenRow {
        id,
        name,
        scopes,
        created_ms,
        expires_ms,
        last_used_ms,
        revoked,
    })
}

fn self_version(conn: &Connection) -> rusqlite::Result<u32> {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
}
