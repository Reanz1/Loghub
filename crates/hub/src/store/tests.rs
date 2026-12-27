use std::sync::Arc;

use loghub_proto::{
    ContainerMetrics, HostMetrics, ImageInfo, Level, LogLine, SourceInfo, SourceKind, SourceState,
    Stream,
};

use super::sqlite;
use super::*;
use crate::auth::scope::Scope;
use crate::crypto::tokens;

fn src(key: &str, name: &str) -> SourceInfo {
    SourceInfo {
        key: key.into(),
        name: name.into(),
        kind: SourceKind::Container,
        stack: None,
        logs_available: true,
        unavailable_reason: None,
        state: SourceState::Running,
        image: None,
    }
}

fn host_metrics(ts_ms: i64, cpu: f32) -> HostMetrics {
    HostMetrics {
        ts_ms,
        cpu_pct: cpu,
        mem_pct: 50.0,
        mem_used_bytes: 1,
        mem_total_bytes: 2,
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
        assert_eq!(s.user_version().unwrap(), 6);
    }
    {
        let s = SqliteStore::open(&path).unwrap();
        assert_eq!(s.user_version().unwrap(), 6);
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
    let cm = ContainerMetrics {
        source: "docker:web".into(),
        ts_ms: 10,
        cpu_pct: 1.5,
        cpu_docker_pct: 3.0,
        mem_pct: 4.0,
        mem_used_bytes: 5,
        mem_limit_bytes: 6,
    };
    s.record_metrics(&h, Origin::Collector, &host_metrics(10, 1.0), &[(sid, cm)])
        .unwrap();
    s.record_metrics(&h, Origin::Collector, &host_metrics(20, 2.0), &[])
        .unwrap();
    s.record_metrics(&h, Origin::Proxmox, &host_metrics(15, 9.0), &[])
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
        must_change: false,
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

/// A host with one source, `n` lines, a collector and metrics for both.
fn populated_host(s: &SqliteStore, name: &str, n: i64) -> (HostId, SourceId, CollectorId) {
    let h = s.create_standalone_host(name).unwrap();
    let sid = s.upsert_sources(&h, &[src("docker:web", "web")]).unwrap()[0].1;
    let lines: Vec<_> = (0..n).map(|i| (sid, line("x", i))).collect();
    s.insert_lines(&lines).unwrap();
    let cid = s.create_collector(&h, &tokens::hash(name)).unwrap();
    record_host_metrics(s, &h, sid);
    (h, sid, cid)
}

/// Runs both removal steps; returns every collector, late ones last.
fn remove_host(s: &SqliteStore, id: &HostId, refuse_reported: bool) -> Vec<CollectorId> {
    let HostDetach::Detached(mut c) = s.detach_host_collectors(id, refuse_reported).unwrap() else {
        panic!("host is reported by Proxmox");
    };
    c.extend(s.purge_host(id).unwrap());
    c
}

fn record_host_metrics(s: &SqliteStore, h: &HostId, sid: SourceId) {
    let cm = ContainerMetrics {
        source: "docker:web".into(),
        ts_ms: 1,
        cpu_pct: 1.0,
        mem_pct: 2.0,
        cpu_docker_pct: 1.0,
        mem_used_bytes: 1,
        mem_limit_bytes: 2,
    };
    s.record_metrics(h, Origin::Collector, &host_metrics(1, 1.0), &[(sid, cm)])
        .unwrap();
}

#[test]
fn remove_host_cascades_everything() {
    let s = SqliteStore::memory().unwrap();
    let (gone, _, cid) = populated_host(&s, "gone", 3);
    let (keep, keep_sid, _) = populated_host(&s, "keep", 2);
    assert_eq!(remove_host(&s, &gone, false), vec![cid]);
    let hosts = s.list_hosts().unwrap();
    assert_eq!(hosts.iter().map(|h| &h.id).collect::<Vec<_>>(), [&keep]);
    assert_eq!(s.count_rows("collectors"), 1);
    assert_eq!(s.count_rows("sources"), 1);
    assert_eq!(s.count_rows("log_lines"), 2);
    // Metrics: only the kept host and its source remain.
    assert_eq!(s.count_rows("metric_latest"), 2);
    let latest = s.latest_metrics().unwrap();
    assert!(latest.hosts.contains_key(&keep));
    assert!(latest.sources.contains_key(&keep_sid));
    assert_eq!(latest.hosts.len() + latest.sources.len(), 2);
}

#[test]
fn detach_host_collectors_unknown_is_not_found() {
    let s = SqliteStore::memory().unwrap();
    assert!(matches!(
        s.detach_host_collectors(&HostId("nope".into()), false),
        Err(StoreError::NotFound)
    ));
}

#[test]
fn remove_host_refuses_reported_guest() {
    let s = SqliteStore::memory().unwrap();
    let mut stopped = guest(102, "b");
    stopped.status = "stopped".into();
    s.upsert_proxmox_guests(&[guest(101, "a"), stopped])
        .unwrap();
    let hosts = s.list_hosts().unwrap();
    for h in &hosts {
        assert_eq!(
            s.detach_host_collectors(&h.id, true).unwrap(),
            HostDetach::ReportedByProxmox
        );
    }
    assert_eq!(s.list_hosts().unwrap().len(), 2);
    // Not refused when no Proxmox is configured, even if still listed.
    remove_host(&s, &hosts[1].id, false);
    // Gone from Proxmox: allowed.
    s.mark_missing_guests_removed(&[]).unwrap();
    remove_host(&s, &hosts[0].id, true);
    assert!(s.list_hosts().unwrap().is_empty());
}

#[test]
fn remove_host_prunes_more_than_one_batch() {
    let s = SqliteStore::memory().unwrap();
    let (big, _, _) = populated_host(&s, "big", 12_000);
    populated_host(&s, "small", 10);
    remove_host(&s, &big, false);
    assert_eq!(s.count_rows("log_lines"), 10);
}

#[test]
fn host_lines_delete_uses_source_index() {
    let s = SqliteStore::memory().unwrap();
    let plan = s
        .query_plan(
            super::sqlite::HOST_LINES_BATCH_SQL,
            rusqlite::params!["h", 10],
        )
        .join("\n");
    assert!(plan.contains("idx_log_lines_source_id"), "plan: {plan}");
}

#[test]
fn upsert_proxmox_guests_counts_created() {
    let s = SqliteStore::memory().unwrap();
    let both = [guest(101, "a"), guest(102, "b")];
    assert_eq!(s.upsert_proxmox_guests(&both).unwrap(), 2);
    assert_eq!(s.upsert_proxmox_guests(&both).unwrap(), 0);
    let gone = s
        .list_hosts()
        .unwrap()
        .into_iter()
        .find(|h| h.proxmox_vmid == Some(102))
        .unwrap();
    remove_host(&s, &gone.id, false);
    assert_eq!(s.upsert_proxmox_guests(&both).unwrap(), 1);
}

#[test]
fn disconnect_proxmox_removes_and_detaches() {
    let s = SqliteStore::memory().unwrap();
    s.upsert_proxmox_guests(&[guest(101, "linked"), guest(102, "bare")])
        .unwrap();
    let hosts = s.list_hosts().unwrap();
    let linked = hosts.iter().find(|h| h.proxmox_vmid == Some(101)).unwrap();
    let bare = hosts.iter().find(|h| h.proxmox_vmid == Some(102)).unwrap();
    s.create_collector(&linked.id, &[1; 32]).unwrap();
    let sid = s
        .upsert_sources(&bare.id, &[src("docker:web", "web")])
        .unwrap()[0]
        .1;
    s.insert_lines(&[(sid, line("x", 1))]).unwrap();
    record_host_metrics(&s, &bare.id, sid);
    let hm = host_metrics(2, 3.0);
    s.record_metrics(&linked.id, Origin::Proxmox, &hm, &[])
        .unwrap();
    s.record_metrics(&linked.id, Origin::Collector, &hm, &[])
        .unwrap();
    let standalone = s.create_standalone_host("plain").unwrap();
    s.set_setting("proxmox", &serde_json::json!({"a": 1}))
        .unwrap();
    s.set_setting("other", &serde_json::json!(1)).unwrap();

    let out = s
        .disconnect_proxmox(&["proxmox", "proxmox_status"])
        .unwrap();
    assert_eq!(
        out,
        ProxmoxDisconnect {
            hosts_removed: 1,
            hosts_detached: 1
        }
    );
    let hosts = s.list_hosts().unwrap();
    assert_eq!(hosts.len(), 2);
    let kept = hosts.iter().find(|h| h.id == linked.id).unwrap();
    assert_eq!(
        (kept.kind.as_str(), kept.status.as_str()),
        ("standalone", "unknown")
    );
    assert!(kept.proxmox_node.is_none() && kept.proxmox_vmid.is_none());
    assert!(hosts.iter().any(|h| h.id == standalone));
    assert_eq!(s.count_rows("sources"), 0);
    assert_eq!(s.count_rows("log_lines"), 0);
    assert!(s.get_setting("proxmox").unwrap().is_none());
    assert!(s.get_setting("other").unwrap().is_some());
    // The collector origin of the kept host survives, Proxmox's is gone.
    let latest = s.latest_metrics().unwrap();
    let sample = &latest.hosts[&linked.id];
    assert!(sample.proxmox.is_none() && sample.collector.is_some());
    // Repeating changes nothing.
    assert_eq!(
        s.disconnect_proxmox(&["proxmox"]).unwrap(),
        ProxmoxDisconnect::default()
    );
}

#[test]
fn writes_for_deleted_host_are_not_found() {
    let s = SqliteStore::memory().unwrap();
    let (h, sid, _) = populated_host(&s, "h", 1);
    remove_host(&s, &h, false);
    assert!(matches!(
        s.insert_lines(&[(sid, line("late", 2))]),
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        s.upsert_sources(&h, &[src("docker:web", "web")]),
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        s.record_metrics(&h, Origin::Collector, &host_metrics(5, 1.0), &[]),
        Err(StoreError::NotFound)
    ));
    assert_eq!(s.count_rows("metric_latest"), 0);
    assert_eq!(s.count_rows("log_lines"), 0);
}

fn fp(b: u8) -> loghub_tls::Fingerprint {
    format!("sha256:{}", format!("{b:02x}").repeat(32))
        .parse()
        .unwrap()
}

#[test]
fn migration_4_adds_link_columns() {
    let s = SqliteStore::memory().unwrap();
    assert_eq!(s.user_version().unwrap(), 6);
    let h = s.create_standalone_host("h").unwrap();
    s.create_collector(&h, &[1u8; 32]).unwrap();
    let row = &s.list_collectors().unwrap()[0];
    assert_eq!(row.dial_addr, None);
    assert_eq!(row.peer_fingerprint, None);
}

#[test]
fn set_collector_link_round_trips() {
    let s = SqliteStore::memory().unwrap();
    let h = s.create_standalone_host("h").unwrap();
    let cid = s.create_collector(&h, &[1u8; 32]).unwrap();
    s.set_collector_link(&cid, Some("192.0.2.50:8444"), Some(&fp(1)))
        .unwrap();
    let row = &s.list_collectors().unwrap()[0];
    assert_eq!(row.dial_addr.as_deref(), Some("192.0.2.50:8444"));
    assert_eq!(row.peer_fingerprint, Some(fp(1)));
    let row = s.collector_by_token(&[1u8; 32]).unwrap().unwrap();
    assert_eq!(row.dial_addr.as_deref(), Some("192.0.2.50:8444"));
    assert_eq!(row.peer_fingerprint, Some(fp(1)));
    s.set_collector_link(&cid, None, None).unwrap();
    let row = &s.list_collectors().unwrap()[0];
    assert_eq!(row.dial_addr, None);
    assert_eq!(row.peer_fingerprint, None);
    assert!(matches!(
        s.set_collector_link(&CollectorId("nope".into()), None, None),
        Err(StoreError::NotFound)
    ));
}

#[test]
fn set_collector_link_refuses_a_used_address() {
    let s = SqliteStore::memory().unwrap();
    let h = s.create_standalone_host("h").unwrap();
    let a = s.create_collector(&h, &[1u8; 32]).unwrap();
    let b = s.create_collector(&h, &[2u8; 32]).unwrap();
    s.set_collector_link(&a, Some("192.0.2.50:8444"), None)
        .unwrap();
    assert!(matches!(
        s.set_collector_link(&b, Some("192.0.2.50:8444"), None),
        Err(StoreError::AlreadyExists)
    ));
    s.set_collector_link(&a, Some("192.0.2.50:8444"), None)
        .unwrap();
    s.set_collector_link(&a, None, None).unwrap();
    s.set_collector_link(&b, None, None).unwrap();
}

#[test]
fn pin_collector_peer_sets_only_once() {
    let s = SqliteStore::memory().unwrap();
    let h = s.create_standalone_host("h").unwrap();
    let cid = s.create_collector(&h, &[1u8; 32]).unwrap();
    assert!(s.pin_collector_peer(&cid, &fp(1)).unwrap());
    assert!(s.pin_collector_peer(&cid, &fp(1)).unwrap());
    assert!(!s.pin_collector_peer(&cid, &fp(2)).unwrap());
    assert_eq!(
        s.list_collectors().unwrap()[0].peer_fingerprint,
        Some(fp(1))
    );
    assert!(matches!(
        s.pin_collector_peer(&CollectorId("nope".into()), &fp(1)),
        Err(StoreError::NotFound)
    ));
}

#[test]
fn sessions_from_schema_4_need_no_password_change() {
    let dir = std::env::temp_dir().join(format!("loghub-v4-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("loghub.db");
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        for sql in &sqlite::MIGRATIONS[..4] {
            conn.execute_batch(sql).unwrap();
        }
        conn.execute_batch("PRAGMA user_version = 4").unwrap();
        conn.execute(
            "INSERT INTO sessions (id_hash, csrf, created_ms, expires_ms, last_seen_ms)
             VALUES (?1, 'c', 1, 2, 1)",
            [[7u8; 32].as_slice()],
        )
        .unwrap();
    }
    let s = SqliteStore::open(&db).unwrap();
    assert!(!s.session(&[7; 32]).unwrap().unwrap().must_change);
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_newer_database_is_refused_with_advice() {
    let dir = std::env::temp_dir().join(format!("loghub-newer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("loghub.db");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("PRAGMA user_version = 99")
        .unwrap();
    let e = SqliteStore::open(&db).err().expect("refused").to_string();
    assert!(e.contains("upgraded by a newer Loghub (schema 99"), "{e}");
    assert!(e.contains("restore a backup"), "{e}");
    std::fs::remove_dir_all(&dir).unwrap();
}

fn with_image(id: &str, version: Option<&str>) -> SourceInfo {
    SourceInfo {
        image: Some(ImageInfo {
            reference: "nginx:latest".into(),
            id: id.into(),
            version: version.map(Into::into),
        }),
        ..src("docker:web", "web")
    }
}

#[test]
fn a_changed_image_id_is_one_update() {
    let s = SqliteStore::memory().unwrap();
    let h = s.create_standalone_host("h").unwrap();
    let put = |i: SourceInfo| detect(&s, &h, i, 0).updates;

    // First sight, also of a source that had no image before.
    assert_eq!(put(src("docker:web", "web")), []);
    assert_eq!(put(with_image("sha256:a", Some("1"))), []);
    assert_eq!(put(with_image("sha256:a", Some("1"))), []);
    // An old collector, or a failed label lookup, erases nothing.
    assert_eq!(put(src("docker:web", "web")), []);
    assert_eq!(put(with_image("sha256:a", None)), []);
    let stored = s.list_sources(&h).unwrap()[0].info.image.clone();
    assert_eq!(stored, with_image("sha256:a", Some("1")).image);

    let updates = put(with_image("sha256:b", None));
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].name, "web");
    assert_eq!(
        updates[0].old,
        with_image("sha256:a", Some("1")).image.unwrap()
    );
    assert_eq!(updates[0].new, with_image("sha256:b", None).image.unwrap());
    assert_eq!(put(with_image("sha256:b", None)), []);
}

#[test]
fn an_update_is_seen_after_a_restart_and_a_recreate() {
    let dir = std::env::temp_dir().join(format!("loghub-image-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("loghub.db");
    let h = {
        let s = SqliteStore::open(&db).unwrap();
        let h = s.create_standalone_host("h").unwrap();
        s.upsert_sources(&h, &[with_image("sha256:a", None)])
            .unwrap();
        h
    };
    let s = SqliteStore::open(&db).unwrap();
    // The container is gone for a moment, then back under the same name.
    s.upsert_sources(&h, &[]).unwrap();
    let updates = detect(&s, &h, with_image("sha256:b", None), 0).updates;
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].old.id, "sha256:a");
    let pending = s.pending_updates(None).unwrap();
    assert_eq!(
        (pending[0].from.id.as_str(), pending[0].to.id.as_str()),
        ("sha256:a", "sha256:b")
    );
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn detect(s: &SqliteStore, h: &HostId, info: SourceInfo, now_ms: i64) -> Upserted {
    let detect = Detect {
        now_ms,
        ..Detect::default()
    };
    s.upsert_sources_detect(h, &[info], &detect).unwrap()
}

#[test]
fn a_quick_change_is_not_a_new_update() {
    let s = SqliteStore::memory().unwrap();
    let h = s.create_standalone_host("h").unwrap();
    let put = |id: &str, at| detect(&s, &h, with_image(id, None), at);
    let pending = || {
        s.pending_updates(Some(&h))
            .unwrap()
            .into_iter()
            .map(|p| format!("{} {}", p.from.id, p.to.id))
            .collect::<Vec<_>>()
    };
    put("a", 0);
    assert_eq!(put("b", 1_000).spent, 1);
    // Still pending: a quick change is charged but not announced, and keeps
    // the first `from`.
    let got = put("c", 2_000);
    assert_eq!((got.spent, got.updates.len()), (1, 0));
    assert_eq!(pending(), ["a c"]);
    let sent = s.pending_updates(None).unwrap().remove(0);
    s.mark_notified(&[(sent.source, sent.to)]).unwrap();
    assert!(pending().is_empty());
    // Just reported and changing again at once: ignored.
    let got = put("d", 3_000);
    assert_eq!((got.updates.len(), got.overflow), (0, 0));
    assert!(pending().is_empty());
    assert_eq!(put("e", 3_000 + IMAGE_SETTLE_MS).updates.len(), 1);
    assert_eq!(pending(), ["d e"]);
}

#[test]
fn changes_over_the_budget_and_outdated_lists_are_not_pending() {
    let s = SqliteStore::memory().unwrap();
    let h = s.create_standalone_host("h").unwrap();
    detect(&s, &h, with_image("a", None), 0);
    let outdated = Detect {
        current: &|| false,
        ..Detect::default()
    };
    let got = s
        .upsert_sources_detect(&h, &[with_image("b", None)], &outdated)
        .unwrap();
    assert_eq!(got, Upserted::default());
    assert_eq!(
        s.list_sources(&h).unwrap()[0].info.image,
        with_image("a", None).image
    );

    let spent = Detect {
        budget: 0,
        ..Detect::default()
    };
    let got = s
        .upsert_sources_detect(&h, &[with_image("b", None)], &spent)
        .unwrap();
    assert_eq!((got.updates.len(), got.overflow), (0, 1));
    assert!(s.pending_updates(None).unwrap().is_empty());
}

#[test]
fn a_pending_source_cannot_change_for_free() {
    let s = SqliteStore::memory().unwrap();
    let h = s.create_standalone_host("h").unwrap();
    let put = |id: &str, n: i64, budget| {
        let detect = Detect {
            now_ms: n * IMAGE_SETTLE_MS,
            budget,
            ..Detect::default()
        };
        s.upsert_sources_detect(&h, &[with_image(id, None)], &detect)
            .unwrap()
    };
    put("a", 0, 9);
    assert_eq!(put("b", 1, 9).spent, 1);
    let again = put("c", 2, 9);
    assert_eq!((again.spent, again.updates.len()), (1, 1));
    // Out of budget: still the latest image, but nothing to announce.
    let over = put("d", 3, 0);
    assert_eq!((over.spent, over.updates.len(), over.overflow), (0, 0, 0));
    assert_eq!(s.pending_updates(Some(&h)).unwrap()[0].to.id, "d");
}
