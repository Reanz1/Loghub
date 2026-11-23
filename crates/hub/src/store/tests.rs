use std::sync::Arc;

use loghub_proto::{
    ContainerMetrics, HostMetrics, Level, LogLine, SourceInfo, SourceKind, SourceState, Stream,
};

use super::*;
use crate::auth::scope::Scope;

fn src(key: &str, name: &str) -> SourceInfo {
    SourceInfo {
        key: key.into(),
        name: name.into(),
        kind: SourceKind::Container,
        stack: None,
        logs_available: true,
        unavailable_reason: None,
        state: SourceState::Running,
    }
}

fn line(text: &str, ts_ms: i64) -> LogLine {
    LogLine {
        source: "docker:web".into(),
        ts_ms,
        level: Level::Info,
        stream: Stream::Stdout,
        text: text.into(),
    }
}

fn guest(vmid: u32, name: &str) -> ProxmoxGuest {
    ProxmoxGuest {
        node: "pve1".into(),
        vmid,
        kind: GuestKind::Lxc,
        name: name.into(),
        status: "running".into(),
        cpu_pct: None,
        mem_pct: None,
    }
}

#[test]
fn migrations_idempotent() {
    let path = std::env::temp_dir().join(format!("loghub-test-{}.db", uuid::Uuid::new_v4()));
    {
        let s = SqliteStore::open(&path).unwrap();
        s.create_standalone_host("a").unwrap();
        assert_eq!(s.user_version().unwrap(), 3);
    }
    {
        let s = SqliteStore::open(&path).unwrap();
        assert_eq!(s.user_version().unwrap(), 3);
        assert_eq!(s.list_hosts().unwrap().len(), 1);
    }
    for suffix in ["", "-wal", "-shm"] {
        let mut p = path.clone().into_os_string();
        p.push(suffix);
        let _ = std::fs::remove_file(p);
    }
}

#[test]
fn source_ids_stable_per_key() {
    let s = SqliteStore::memory().unwrap();
    let h1 = s.create_standalone_host("one").unwrap();
    let h2 = s.create_standalone_host("two").unwrap();
    let a = s.upsert_sources(&h1, &[src("docker:web", "web")]).unwrap();
    let mut changed = src("docker:web", "web2");
    changed.state = SourceState::Exited;
    changed.stack = Some("stk".into());
    changed.logs_available = false;
    changed.unavailable_reason = Some("why".into());
    let b = s.upsert_sources(&h1, &[changed.clone()]).unwrap();
    assert_eq!(a, b);
    let rows = s.list_sources(&h1).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].info, changed);
    let c = s.upsert_sources(&h2, &[src("docker:web", "web")]).unwrap();
    assert_ne!(a[0].1, c[0].1);
}

#[test]
fn logs_before_paginates_oldest_first() {
    let s = SqliteStore::memory().unwrap();
    let h = s.create_standalone_host("h").unwrap();
    let sid = s.upsert_sources(&h, &[src("docker:web", "web")]).unwrap()[0].1;
    let batch: Vec<_> = (1..=5).map(|i| (sid, line(&format!("l{i}"), i))).collect();
    let ids = s.insert_lines(&batch).unwrap();
    assert_eq!(ids.len(), 5);
    let page = s.logs_before(sid, None, 2).unwrap();
    assert_eq!(
        page.iter().map(|l| l.id).collect::<Vec<_>>(),
        vec![ids[3], ids[4]]
    );
    let page = s.logs_before(sid, Some(ids[3]), 2).unwrap();
    assert_eq!(
        page.iter().map(|l| l.id).collect::<Vec<_>>(),
        vec![ids[1], ids[2]]
    );
    assert_eq!(page[0].source_id, sid);
    assert_eq!(page[0].level, Level::Info);
    assert_eq!(page[0].stream, Stream::Stdout);
}

#[test]
fn error_counts_since_uses_time_index() {
    let s = SqliteStore::memory().unwrap();
    let h = s.create_standalone_host("h").unwrap();
    let sid = s.upsert_sources(&h, &[src("docker:web", "web")]).unwrap()[0].1;
    let err = |ts| LogLine {
        level: Level::Error,
        ..line("boom", ts)
    };
    s.insert_lines(&[
        (sid, err(10)),
        (sid, err(100)),
        (sid, err(200)),
        (sid, line("fine", 150)),
    ])
    .unwrap();
    let counts = s.error_counts_since(100).unwrap();
    assert_eq!(counts.get(&sid), Some(&2));

    let plan = s
        .query_plan(super::sqlite::ERROR_COUNTS_SQL, rusqlite::params![100, 0])
        .join("\n");
    assert!(plan.contains("idx_log_lines_ts"), "plan: {plan}");
    assert!(!plan.contains("idx_log_lines_source_id"), "plan: {plan}");
}

#[test]
fn source_exists_only_for_stored_ids() {
    let s = SqliteStore::memory().unwrap();
    let host = s.create_standalone_host("h").unwrap();
    let sid = s.upsert_sources(&host, &[src("docker:a", "a")]).unwrap()[0].1;
    assert!(s.source_exists(sid).unwrap());
    assert!(!s.source_exists(SourceId(sid.0 + 1000)).unwrap());
}

#[test]
fn second_admin_rejected() {
    let s = SqliteStore::memory().unwrap();
    assert!(s.admin().unwrap().is_none());
    s.create_admin("root", "hash1").unwrap();
    assert!(matches!(
        s.create_admin("other", "hash2"),
        Err(StoreError::AlreadyExists)
    ));
    assert_eq!(s.admin().unwrap().unwrap().username, "root");
}

#[test]
fn proxmox_upsert_updates_not_duplicates() {
    let s = SqliteStore::memory().unwrap();
    let mut g = guest(101, "old");
    g.cpu_pct = Some(5.0);
    g.mem_pct = Some(6.0);
    s.upsert_proxmox_guests(&[g]).unwrap();
    assert_eq!(s.latest_metrics().unwrap(), LatestMetrics::default());
    let id1 = s.list_hosts().unwrap()[0].id.clone();
    s.upsert_proxmox_guests(&[guest(101, "new")]).unwrap();
    let hosts = s.list_hosts().unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].name, "new");
    assert_eq!(hosts[0].id, id1);
    assert_eq!(hosts[0].kind, "lxc");
    assert_eq!(hosts[0].proxmox_node.as_deref(), Some("pve1"));
    assert_eq!(hosts[0].proxmox_vmid, Some(101));
}

#[test]
fn text_stored_verbatim() {
    let s = SqliteStore::memory().unwrap();
    let h = s.create_standalone_host("h").unwrap();
    let sid = s.upsert_sources(&h, &[src("docker:web", "web")]).unwrap()[0].1;
    let text = "token=abc'; DROP TABLE log_lines;--  \t ünï 192.0.2.7 \u{1b}[0m";
    s.insert_lines(&[(sid, line(text, 1))]).unwrap();
    assert_eq!(s.logs_before(sid, None, 10).unwrap()[0].text, text);
}

#[test]
fn collectors_lifecycle_keeps_host() {
    let s = SqliteStore::memory().unwrap();
    let h = s.create_standalone_host("h").unwrap();
    let hash = [7u8; 32];
    let cid = s.create_collector(&h, &hash).unwrap();
    assert!(matches!(
        s.create_collector(&h, &hash),
        Err(StoreError::AlreadyExists)
    ));
    s.touch_collector(&cid, "0.1.0", "TLS13", 1234).unwrap();
    let row = s.collector_by_token(&hash).unwrap().unwrap();
    assert_eq!(row.id, cid);
    assert_eq!(row.last_seen_ms, Some(1234));
    assert_eq!(row.version.as_deref(), Some("0.1.0"));
    assert!(s.collector_by_token(&[0u8; 32]).unwrap().is_none());
    let sid = s.upsert_sources(&h, &[src("docker:web", "web")]).unwrap()[0].1;
    s.insert_lines(&[(sid, line("x", 1))]).unwrap();
    s.delete_collector(&cid).unwrap();
    assert!(matches!(
        s.delete_collector(&cid),
        Err(StoreError::NotFound)
    ));
    assert!(s.list_collectors().unwrap().is_empty());
    assert_eq!(s.list_hosts().unwrap().len(), 1);
    assert_eq!(s.logs_before(sid, None, 10).unwrap().len(), 1);
}

#[test]
fn metrics_latest_per_origin() {
    let s = SqliteStore::memory().unwrap();
    let h = s.create_standalone_host("h").unwrap();
    let sid = s.upsert_sources(&h, &[src("docker:web", "web")]).unwrap()[0].1;
    let hm = |ts, cpu| HostMetrics {
        ts_ms: ts,
        cpu_pct: cpu,
        mem_pct: 50.0,
        mem_used_bytes: 1,
        mem_total_bytes: 2,
    };
    let cm = ContainerMetrics {
        source: "docker:web".into(),
        ts_ms: 10,
        cpu_pct: 1.5,
        cpu_docker_pct: 3.0,
        mem_pct: 4.0,
        mem_used_bytes: 5,
        mem_limit_bytes: 6,
    };
    s.record_metrics(&h, Origin::Collector, &hm(10, 1.0), &[(sid, cm)])
        .unwrap();
    s.record_metrics(&h, Origin::Collector, &hm(20, 2.0), &[])
        .unwrap();
    s.record_metrics(&h, Origin::Proxmox, &hm(15, 9.0), &[])
        .unwrap();
    let l = s.latest_metrics().unwrap();
    let ho = &l.hosts[&h];
    assert_eq!(ho.collector.as_ref().unwrap().ts_ms, 20);
    assert_eq!(ho.collector.as_ref().unwrap().cpu_pct, 2.0);
    assert_eq!(ho.proxmox.as_ref().unwrap().cpu_pct, 9.0);
    let so = &l.sources[&sid];
    assert_eq!(so.collector.as_ref().unwrap().cpu_docker_pct, 3.0);
    assert!(so.proxmox.is_none());
    // Phase 1 keeps only the latest sample: nothing reads history yet, and
    // an unread, unpruned table would only grow.
    assert_eq!(s.count_rows("metric_samples"), 0);
}

#[test]
fn prune_logs_deletes_only_older_lines() {
    let s = SqliteStore::memory().unwrap();
    let h = s.create_standalone_host("h").unwrap();
    let sid = s.upsert_sources(&h, &[src("docker:web", "web")]).unwrap()[0].1;
    let rows: Vec<_> = [100, 199, 200, 300]
        .into_iter()
        .map(|ts| (sid, line(&format!("at {ts}"), ts)))
        .collect();
    s.insert_lines(&rows).unwrap();
    assert_eq!(s.prune_logs_before(200).unwrap(), 2);
    let left: Vec<_> = s
        .logs_before(sid, None, 10)
        .unwrap()
        .into_iter()
        .map(|l| l.ts_ms)
        .collect();
    assert_eq!(left, [200, 300]);
    assert_eq!(s.prune_logs_before(200).unwrap(), 0);
}

#[test]
fn guests_missing_from_a_poll_are_marked_removed() {
    let s = SqliteStore::memory().unwrap();
    s.upsert_proxmox_guests(&[guest(101, "a"), guest(102, "b")])
        .unwrap();
    let solo = s.create_standalone_host("solo").unwrap();
    let n = s
        .mark_missing_guests_removed(&[("pve1".to_string(), 101)])
        .unwrap();
    assert_eq!(n, 1);
    let status = |name: &str| {
        s.list_hosts()
            .unwrap()
            .into_iter()
            .find(|h| h.name == name)
            .unwrap()
            .status
    };
    assert_eq!(status("a"), "running");
    assert_eq!(status("b"), "removed");
    // Standalone hosts are not Proxmox inventory.
    assert!(
        s.list_hosts()
            .unwrap()
            .iter()
            .any(|h| h.id == solo && h.status == "unknown")
    );
    // A guest that comes back is restored by the next upsert.
    s.upsert_proxmox_guests(&[guest(102, "b")]).unwrap();
    assert_eq!(status("b"), "running");
}

#[test]
fn settings_and_sessions() {
    let s = SqliteStore::memory().unwrap();
    assert!(s.get_setting("k").unwrap().is_none());
    s.set_setting("k", &serde_json::json!({"a": 1})).unwrap();
    s.set_setting("k", &serde_json::json!([2])).unwrap();
    assert_eq!(s.get_setting("k").unwrap().unwrap(), serde_json::json!([2]));
    let row = SessionRow {
        id_hash: [1; 32],
        csrf: "c".into(),
        created_ms: 1,
        expires_ms: 100,
        last_seen_ms: 1,
    };
    s.create_session(&row).unwrap();
    assert_eq!(s.session(&[1; 32]).unwrap().unwrap(), row);
    s.touch_session(&[1; 32], 50, 200).unwrap();
    let touched = s.session(&[1; 32]).unwrap().unwrap();
    assert_eq!((touched.last_seen_ms, touched.expires_ms), (50, 200));
    s.delete_session(&[1; 32]).unwrap();
    assert!(s.session(&[1; 32]).unwrap().is_none());
}

#[tokio::test]
async fn blocking_runs_and_propagates_panic() {
    let store: Arc<dyn Store> = Arc::new(SqliteStore::memory().unwrap());
    let n = blocking(store.clone(), |s| s.list_hosts().unwrap().len()).await;
    assert_eq!(n, 0);
    let h = tokio::spawn(blocking(store, |_| -> () { panic!("boom") }));
    assert!(h.await.unwrap_err().is_panic());
}

#[test]
fn api_token_roundtrip() {
    let s = SqliteStore::memory().unwrap();
    let hash = [7u8; 32];
    let scopes = [Scope::ReadLogs, Scope::ReadMetrics];
    let id = s
        .create_api_token("widget", &hash, &scopes, Some(9_000), 1_000)
        .unwrap();
    let row = s.api_token_by_hash(&hash).unwrap().unwrap();
    assert_eq!(row.id, id);
    assert_eq!(row.name, "widget");
    assert_eq!(row.scopes, scopes);
    assert_eq!(row.created_ms, 1_000);
    assert_eq!(row.expires_ms, Some(9_000));
    assert_eq!(row.last_used_ms, None);
    assert!(!row.revoked);
    assert!(s.api_token_by_hash(&[8u8; 32]).unwrap().is_none());
    let list = s.list_api_tokens().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id);
    assert!(!format!("{row:?}").contains("hash"));
}

#[test]
fn api_token_revoke() {
    let s = SqliteStore::memory().unwrap();
    let hash = [1u8; 32];
    let id = s
        .create_api_token("a", &hash, &[Scope::Admin], None, 1)
        .unwrap();
    assert!(s.revoke_api_token(id).unwrap());
    assert!(s.api_token_by_hash(&hash).unwrap().unwrap().revoked);
    // Only the first revoke reports a change.
    assert!(!s.revoke_api_token(id).unwrap());
    assert!(!s.revoke_api_token(id + 100).unwrap());
}

#[test]
fn api_token_touch() {
    let s = SqliteStore::memory().unwrap();
    let hash = [2u8; 32];
    let id = s
        .create_api_token("a", &hash, &[Scope::ReadMetrics], None, 1)
        .unwrap();
    s.touch_api_token(id, 5_000).unwrap();
    assert_eq!(
        s.api_token_by_hash(&hash).unwrap().unwrap().last_used_ms,
        Some(5_000)
    );
}

fn seeded_for_query(s: &SqliteStore) -> SourceId {
    let h = s.create_standalone_host("h").unwrap();
    let sid = s.upsert_sources(&h, &[src("docker:web", "web")]).unwrap()[0].1;
    let mk = |text: &str, ts, level| {
        let mut l = line(text, ts);
        l.level = level;
        (sid, l)
    };
    s.insert_lines(&[
        mk("early error", 100, Level::Error),
        mk("mid warn", 200, Level::Warn),
        mk("mid info", 210, Level::Info),
        mk("mid unknown", 220, Level::Unknown),
        mk("late error", 300, Level::Error),
        mk("disk 50%_done\\ ok", 250, Level::Info),
        mk("disk 50xxdone\\ no", 251, Level::Info),
    ])
    .unwrap();
    sid
}

fn texts(v: &[(SourceId, StoredLine)]) -> Vec<&str> {
    v.iter().map(|(_, l)| l.text.as_str()).collect()
}

#[test]
fn query_logs_filters() {
    let s = SqliteStore::memory().unwrap();
    let sid = seeded_for_query(&s);
    let base = LogQuery {
        limit: 100,
        ..LogQuery::default()
    };
    // time window, inclusive
    let r = s
        .query_logs(&LogQuery {
            since_ms: Some(200),
            until_ms: Some(220),
            ..base.clone()
        })
        .unwrap();
    assert_eq!(texts(&r), ["mid warn", "mid info", "mid unknown"]);
    assert_eq!(r[0].0, sid);
    // level >= warn: error and warn only, never unknown
    let r = s
        .query_logs(&LogQuery {
            min_level: Some(Level::Warn),
            ..base.clone()
        })
        .unwrap();
    assert_eq!(texts(&r), ["early error", "mid warn", "late error"]);
    // no level filter keeps unknown
    assert_eq!(s.query_logs(&base).unwrap().len(), 7);
    // literal match of % _ \ , case-insensitive
    let r = s
        .query_logs(&LogQuery {
            q: Some("50%_DONE\\".into()),
            ..base.clone()
        })
        .unwrap();
    assert_eq!(texts(&r), ["disk 50%_done\\ ok"]);
    // source filter
    let r = s
        .query_logs(&LogQuery {
            sources: Some(vec![SourceId(sid.0 + 99)]),
            ..base
        })
        .unwrap();
    assert!(r.is_empty());
}

#[test]
fn query_logs_limit_takes_newest_returns_oldest_first() {
    let s = SqliteStore::memory().unwrap();
    let sid = seeded_for_query(&s);
    let all = s
        .query_logs(&LogQuery {
            limit: 100,
            ..LogQuery::default()
        })
        .unwrap();
    let r = s
        .query_logs(&LogQuery {
            limit: 2,
            ..LogQuery::default()
        })
        .unwrap();
    assert_eq!(texts(&r), ["disk 50%_done\\ ok", "disk 50xxdone\\ no"]);
    let r2 = s
        .query_logs(&LogQuery {
            limit: 2,
            before_id: Some(r[0].1.id),
            sources: Some(vec![sid]),
            ..LogQuery::default()
        })
        .unwrap();
    assert_eq!(texts(&r2), ["mid unknown", "late error"]);
    assert_eq!(all.len(), 7);
}
