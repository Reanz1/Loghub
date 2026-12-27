//! The notifier task: follows [`AppState::live`] and sends a message when an
//! update run ends, or when a host's container updates have gone quiet.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use loghub_tls::Fingerprint;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;

use super::run::{Counts, Limiter, Runs, SourceName, Updates, combined, combined_updates};
use super::send::{Message, Sender, client};
use super::{NotifyConfig, QUIET_SECS, is_updates_log, stored};
use crate::crypto::secretbox::SecretBox;
use crate::ingest::LiveEvent;
use crate::now_ms;
use crate::state::AppState;
use crate::store::{self, HostId, SourceId, Store};

/// More runs, or hosts with container updates, than this ending together are
/// reported in one message.
const MAX_SEPARATE: usize = 3;
/// How long shutdown waits for sends in flight.
const DRAIN: Duration = Duration::from_secs(3);

/// Names as last read from the store.
#[derive(Default)]
struct Names {
    hosts: HashMap<HostId, String>,
    /// Host and name of every source, and whether it is an update log.
    sources: HashMap<SourceId, (bool, SourceName)>,
}

fn read_names(store: &dyn Store) -> store::Result<Names> {
    let mut out = Names::default();
    for host in store.list_hosts()? {
        out.hosts.insert(host.id.clone(), host.name.clone());
        for s in store.list_sources(&host.id)? {
            let updates = is_updates_log(&s.info);
            let name = SourceName {
                host: host.name.clone(),
                source: s.info.name,
            };
            out.sources.insert(s.id, (updates, name));
        }
    }
    Ok(out)
}

/// The messages of one firing and where they go. Holds the token: no `Debug`.
struct Batch {
    config: NotifyConfig,
    token: Option<String>,
    messages: Vec<Message>,
}

struct Notifier {
    store: Arc<dyn Store>,
    secrets: Arc<SecretBox>,
    names: Names,
    /// The inventory may differ from `names`.
    stale: bool,
    runs: Runs,
    updates: Updates,
    limiter: Limiter,
    /// Quiet time as of the last firing. The shortest one until then, so the
    /// first firing comes early enough to read the real value. A lowered
    /// setting applies from the next firing on.
    quiet: Duration,
}

impl Notifier {
    fn new(state: &AppState) -> Notifier {
        Notifier {
            store: Arc::clone(&state.store),
            secrets: Arc::clone(&state.secrets),
            names: Names::default(),
            stale: true,
            runs: Runs::default(),
            updates: Updates::default(),
            limiter: Limiter::default(),
            quiet: Duration::from_secs((*QUIET_SECS.start()).into()),
        }
    }

    async fn reload_names(&mut self) {
        match store::blocking(self.store.clone(), |s| read_names(s)).await {
            Ok(names) => {
                self.names = names;
                self.stale = false;
            }
            Err(e) => tracing::warn!(error = %e, "notify: cannot list sources"),
        }
    }

    async fn on_event(&mut self, event: Result<LiveEvent, RecvError>) {
        match event {
            Ok(LiveEvent::Lines { source, lines }) => {
                // New sources are announced before their lines, so a miss
                // with a fresh cache needs no second look.
                if self.stale && !self.names.sources.contains_key(&source) {
                    self.reload_names().await;
                }
                if let Some((true, name)) = self.names.sources.get(&source) {
                    self.runs
                        .push(source, name, &lines, Instant::now(), now_ms());
                }
            }
            Ok(LiveEvent::InventoryChanged) => self.stale = true,
            Ok(LiveEvent::ContainerUpdated { host, update }) => {
                self.updates.push(&host, &update, Instant::now());
            }
            Ok(LiveEvent::Metrics { .. }) | Err(RecvError::Closed) => {}
            Err(RecvError::Lagged(missed)) => {
                tracing::warn!(missed, "notify: lagged");
                self.stale = true;
                self.runs.mark_lagged();
            }
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        [
            self.runs.next_deadline(self.quiet),
            self.updates.next_deadline(self.quiet),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Takes the runs and container updates that are due and turns them into
    /// messages. The settings are read here, so a change applies without a
    /// restart. What ends while notifications (or its kind) are off is
    /// dropped.
    async fn fire(&mut self) -> Option<Batch> {
        let config = match store::blocking(self.store.clone(), |s| stored(s)).await {
            Ok(c) => {
                let secs = c.quiet_secs.clamp(*QUIET_SECS.start(), *QUIET_SECS.end());
                self.quiet = Duration::from_secs(secs.into());
                Some(c)
            }
            Err(e) => {
                tracing::warn!(error = %e, "notify: cannot read settings");
                None
            }
        };
        let now = Instant::now();
        let mut due = self.runs.take_due(now, self.quiet);
        let mut updated = self.updates.take_due(now, self.quiet);
        let config = config.filter(|c| c.enabled && c.complete())?;
        if !config.os_updates {
            due.clear();
        }
        if !config.container_updates {
            updated.clear();
        }
        if due.is_empty() && updated.is_empty() {
            return None;
        }
        if self.stale {
            self.reload_names().await;
        }
        // Current names; a source that is gone is not reported.
        let mut runs: Vec<_> = due
            .into_iter()
            .filter_map(|(id, mut run)| {
                run.name = self.names.sources.get(&id)?.1.clone();
                Some(run)
            })
            .collect();
        // A host that is gone is not reported.
        let mut hosts: Vec<_> = updated
            .into_iter()
            .filter_map(|(id, mut batch)| {
                batch.host = self.names.hosts.get(&id)?.clone();
                Some(batch)
            })
            .collect();
        if runs.is_empty() && hosts.is_empty() {
            return None;
        }
        hosts.sort_by(|a, b| a.host.cmp(&b.host));
        runs.sort_by(|a, b| (&a.name.host, &a.name.source).cmp(&(&b.name.host, &b.name.source)));
        let Ok(token) = config.open_token(&self.secrets) else {
            tracing::warn!("notify: stored token cannot be opened; enter it again");
            return None;
        };
        let run_count = |runs| Counts {
            runs,
            containers: 0,
        };
        let container_count = |containers| Counts {
            runs: 0,
            containers,
        };
        let mut pending = if runs.len() > MAX_SEPARATE {
            vec![(run_count(runs.len()), combined(&runs))]
        } else {
            runs.iter().map(|r| (run_count(1), r.message())).collect()
        };
        if hosts.len() > MAX_SEPARATE {
            let total = hosts.iter().map(|h| h.items.len()).sum();
            pending.push((container_count(total), combined_updates(&hosts)));
        } else {
            pending.extend(
                hosts
                    .iter()
                    .map(|h| (container_count(h.items.len()), h.message())),
            );
        }
        let now = Instant::now();
        let mut messages = Vec::new();
        for (count, mut message) in pending {
            match self.limiter.admit(now, count, &mut message) {
                Ok(()) => messages.push(message),
                Err(true) => tracing::warn!("notify: rate limit reached; dropping updates"),
                Err(false) => {}
            }
        }
        Some(Batch {
            config,
            token,
            messages,
        })
    }
}

/// Runs until `stop` fires or the channel closes, then gives the sends in
/// flight [`DRAIN`] to finish. What is not due yet is lost.
async fn run(
    mut n: Notifier,
    mut rx: broadcast::Receiver<LiveEvent>,
    mut stop: oneshot::Receiver<()>,
    mut deliver: impl FnMut(Batch, &mut JoinSet<()>),
) {
    let mut sends = JoinSet::new();
    loop {
        let deadline = n.next_deadline();
        tokio::select! {
            _ = &mut stop => break,
            event = rx.recv() => {
                if matches!(event, Err(RecvError::Closed)) {
                    break;
                }
                n.on_event(event).await;
            }
            () = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)),
                if deadline.is_some() =>
            {
                if let Some(batch) = n.fire().await {
                    deliver(batch, &mut sends);
                }
            }
            Some(_) = sends.join_next(), if !sends.is_empty() => {}
        }
    }
    // Dropping `sends` aborts whatever is still running after this.
    let _ = tokio::time::timeout(DRAIN, async { while sends.join_next().await.is_some() {} }).await;
}

/// Sends over HTTP, each message on its own task so a slow server cannot make
/// the subscriber lag. One client serves all sends until the pin changes.
fn http_delivery() -> impl FnMut(Batch, &mut JoinSet<()>) {
    let mut cached: Option<(Option<Fingerprint>, reqwest::Client)> = None;
    move |batch, sends| {
        let pin = batch.config.fingerprint;
        if cached.as_ref().is_none_or(|(p, _)| *p != pin) {
            cached = client(pin).map(|c| (pin, c));
        }
        let http = cached.as_ref().map(|(_, c)| c.clone());
        let service = batch.config.service.name();
        for message in batch.messages {
            let sender = Sender::with_client(&batch.config, batch.token.clone(), http.clone());
            sends.spawn(async move {
                if let Err(e) = sender.send(&message).await {
                    tracing::warn!(service, error = %e, "notify: send failed");
                }
            });
        }
    }
}

/// The running notifier.
pub struct NotifierHandle {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl NotifierHandle {
    /// Stops the notifier, waiting a short while for sends in flight.
    pub async fn shutdown(self) {
        let _ = self.stop.send(());
        if let Err(e) = self.task.await {
            tracing::warn!(error = %e, "notify: task failed");
        }
    }
}

/// Watches [`LiveEvent::Lines`] of update logs and
/// [`LiveEvent::ContainerUpdated`], and sends one notification per run and per
/// host's batch of container updates. Subscribes before returning, so events sent after the call are not
/// missed. Ends when the channel closes or on
/// [`NotifierHandle::shutdown`].
pub fn spawn(state: &AppState) -> NotifierHandle {
    let rx = state.live.subscribe();
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(run(Notifier::new(state), rx, stopped, http_delivery()));
    NotifierHandle { stop, task }
}

#[cfg(test)]
mod tests {
    //! The real loop with paused time and the messages captured instead of
    //! sent: waits below take no real time.

    use loghub_proto::{ImageInfo, Level, SourceInfo, SourceKind, SourceState, Stream};
    use tokio::sync::mpsc;

    use super::*;
    use crate::notify::SETTING;
    use crate::store::{ImageUpdate, SqliteStore, StoredLine};

    struct Rig {
        state: AppState,
        host: HostId,
        sent: mpsc::UnboundedReceiver<Message>,
        stop: oneshot::Sender<()>,
        task: JoinHandle<()>,
    }

    fn settings(state: &AppState, enabled: bool) {
        let value = serde_json::json!({
            "enabled": enabled, "url": "https://ntfy.example.com", "topic": "updates",
            "quiet_secs": 10,
        });
        state.store.set_setting(SETTING, &value).unwrap();
    }

    fn rig() -> Rig {
        let state = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
        settings(&state, true);
        let host = state.store.create_standalone_host("nas").unwrap();
        let (tx, sent) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel();
        let rx = state.live.subscribe();
        let task = tokio::spawn(run(Notifier::new(&state), rx, stopped, move |batch, _| {
            for m in batch.messages {
                tx.send(m).unwrap();
            }
        }));
        Rig {
            state,
            host,
            sent,
            stop,
            task,
        }
    }

    impl Rig {
        /// Adds or renames the update log `os` and announces the change.
        fn source(&self, os: &str, name: &str) -> SourceId {
            let info = SourceInfo {
                key: format!("file:/var/log/{os}-updates.log"),
                name: name.into(),
                kind: SourceKind::File,
                stack: None,
                logs_available: true,
                unavailable_reason: None,
                state: SourceState::Running,
                image: None,
            };
            let ids = self
                .state
                .store
                .upsert_sources(&self.host, &[info])
                .unwrap();
            self.state.publish(LiveEvent::InventoryChanged);
            ids[0].1
        }

        fn lines(&self, source: SourceId, text: &str, age: Duration) {
            self.state.publish(LiveEvent::Lines {
                source,
                lines: Arc::from([StoredLine {
                    id: 1,
                    source_id: source,
                    ts_ms: now_ms() - age.as_millis() as i64,
                    level: Level::Info,
                    stream: Stream::File,
                    text: text.into(),
                }]),
            });
        }

        fn line(&self, source: SourceId, text: &str) {
            self.lines(source, text, Duration::ZERO);
        }

        /// Reports `name` as updated on `host`; images are `(digit, version)`.
        fn updated(&self, host: &HostId, name: &str, old: Image, new: Image) {
            let image = |(digit, version): Image| ImageInfo {
                reference: format!("{name}/{name}:latest"),
                id: format!("sha256:{}", digit.to_string().repeat(64)),
                version: version.map(Into::into),
            };
            self.state.publish(LiveEvent::ContainerUpdated {
                host: host.clone(),
                update: Arc::new(ImageUpdate {
                    source: SourceId(1),
                    name: name.into(),
                    old: image(old),
                    new: image(new),
                }),
            });
        }

        fn kinds(&self, os_updates: bool, container_updates: bool) {
            let value = serde_json::json!({
                "enabled": true, "url": "https://ntfy.example.com", "topic": "updates",
                "quiet_secs": 10, "os_updates": os_updates,
                "container_updates": container_updates,
            });
            self.state.store.set_setting(SETTING, &value).unwrap();
        }

        /// Lets `secs` of paused time pass and returns what was sent.
        async fn after(&mut self, secs: u64) -> Vec<Message> {
            tokio::time::sleep(Duration::from_secs(secs)).await;
            std::iter::from_fn(|| self.sent.try_recv().ok()).collect()
        }

        async fn stop(self) {
            let _ = self.stop.send(());
            self.task.await.unwrap();
        }
    }

    type Image = (char, Option<&'static str>);
    const OLD: Image = ('a', None);
    const NEW: Image = ('b', None);

    fn titles(sent: &[Message]) -> Vec<&str> {
        sent.iter().map(|m| m.title.as_str()).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_due_while_disabled_is_dropped() {
        let mut rig = rig();
        let id = rig.source("alpine", "alpine updates");
        settings(&rig.state, false);
        rig.line(id, "a");
        assert_eq!(rig.after(11).await, []);
        settings(&rig.state, true);
        assert_eq!(rig.after(3600).await, []);
        rig.line(id, "b");
        assert_eq!(rig.after(11).await[0].body, "1 new line\n\nb");
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn names_are_the_ones_at_firing_time_and_removed_sources_are_dropped() {
        let mut rig = rig();
        let id = rig.source("alpine", "old name");
        rig.line(id, "a");
        rig.after(1).await;
        rig.source("alpine", "new name");
        assert_eq!(titles(&rig.after(11).await), ["nas: new name ran"]);

        rig.line(id, "b");
        rig.after(1).await;
        rig.state
            .store
            .detach_host_collectors(&rig.host, false)
            .unwrap();
        rig.state.store.purge_host(&rig.host).unwrap();
        rig.state.publish(LiveEvent::InventoryChanged);
        assert_eq!(rig.after(60).await, []);
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn arriving_backfill_is_ignored() {
        let mut rig = rig();
        let id = rig.source("alpine", "alpine updates");
        rig.lines(id, "last week", Duration::from_secs(7 * 24 * 3600));
        assert_eq!(rig.after(3600).await, []);
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_chatty_run_is_reported_after_15_minutes() {
        let mut rig = rig();
        let id = rig.source("alpine", "alpine updates");
        for _ in 0..179 {
            rig.line(id, "x");
            assert_eq!(rig.after(5).await, []);
        }
        rig.line(id, "x");
        let sent = rig.after(6).await;
        assert_eq!(sent.len(), 1);
        assert!(sent[0].body.starts_with("180 new lines\n"), "{sent:?}");
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn many_runs_ending_together_make_one_message() {
        let mut rig = rig();
        for i in 0..3 {
            let id = rig.source(&format!("os{i}"), &format!("os{i} updates"));
            rig.line(id, "x");
        }
        assert_eq!(rig.after(11).await.len(), 3);

        for i in 0..5 {
            let id = rig.source(&format!("os{i}"), &format!("os{i} updates"));
            rig.line(id, "x");
        }
        let sent = rig.after(11).await;
        assert_eq!(titles(&sent), ["5 update runs"]);
        assert!(sent[0].body.starts_with("nas: os0 updates: 1 new line\n"));
        assert!(sent[0].body.ends_with("nas: os4 updates: 1 new line"));
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn messages_over_the_rate_limit_are_dropped_and_counted() {
        let mut rig = rig();
        let id = rig.source("alpine", "alpine updates");
        let mut sent = Vec::new();
        for _ in 0..13 {
            rig.line(id, "x");
            sent.extend(rig.after(11).await);
        }
        assert_eq!(sent.len(), 10);
        rig.after(600).await;
        rig.line(id, "y");
        assert_eq!(
            rig.after(11).await[0].body,
            "3 update runs not reported (rate limit)\n1 new line\n\ny"
        );
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_lag_is_noted_on_open_runs() {
        let mut rig = rig();
        let id = rig.source("alpine", "alpine updates");
        rig.line(id, "a");
        rig.after(1).await;
        // More than the channel holds, sent without yielding.
        for _ in 0..=crate::state::LIVE_CAPACITY {
            rig.state.publish(LiveEvent::InventoryChanged);
        }
        assert_eq!(
            rig.after(11).await[0].body,
            "1 new line\nSome lines may be missing.\n\na"
        );
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_waits_briefly_for_sends_in_flight() {
        for (send_secs, finishes) in [(2, true), (60, false)] {
            let state = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
            settings(&state, true);
            let host = state.store.create_standalone_host("nas").unwrap();
            let (tx, mut done) = mpsc::unbounded_channel();
            let (stop, stopped) = oneshot::channel();
            let rx = state.live.subscribe();
            let task = tokio::spawn(run(Notifier::new(&state), rx, stopped, move |_, sends| {
                let tx = tx.clone();
                sends.spawn(async move {
                    tokio::time::sleep(Duration::from_secs(send_secs)).await;
                    let _ = tx.send(());
                });
            }));
            let rig = Rig {
                state,
                host,
                sent: mpsc::unbounded_channel().1,
                stop,
                task,
            };
            let id = rig.source("alpine", "alpine updates");
            rig.line(id, "a");
            tokio::time::sleep(Duration::from_millis(10_500)).await;
            rig.stop().await;
            assert_eq!(done.try_recv().is_ok(), finishes, "{send_secs}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_hosts_container_updates_make_one_message() {
        let mut rig = rig();
        let host = rig.host.clone();
        rig.updated(&host, "web", ('a', Some("1.0")), ('b', Some("1.1")));
        assert_eq!(rig.after(9).await, []);
        rig.updated(&host, "db", OLD, ('b', Some("16")));
        assert_eq!(rig.after(9).await, []);
        let sent = rig.after(2).await;
        assert_eq!(
            sent,
            [Message {
                title: "nas: 2 containers updated".into(),
                body: "db: db/db:latest aaaaaaaaaaaa → bbbbbbbbbbbb\n\
                       web: web/web:latest 1.0 → 1.1"
                    .into(),
                errors: false,
                containers: true,
            }]
        );

        // Updated twice before sending: from the first image to the last.
        // An unchanged version label says nothing, so the ids do.
        rig.updated(&host, "web", ('a', Some("1")), ('b', Some("1")));
        rig.updated(&host, "web", ('b', Some("1")), ('c', Some("1")));
        let sent = rig.after(11).await;
        assert_eq!(titles(&sent), ["nas: web updated"]);
        assert_eq!(
            sent[0].body,
            "web: web/web:latest aaaaaaaaaaaa → cccccccccccc"
        );
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn many_hosts_updating_together_make_one_message() {
        let mut rig = rig();
        for i in 0..4 {
            let host = rig
                .state
                .store
                .create_standalone_host(&format!("h{i}"))
                .unwrap();
            rig.state.publish(LiveEvent::InventoryChanged);
            rig.updated(&host, "web", OLD, NEW);
        }
        let sent = rig.after(11).await;
        assert_eq!(titles(&sent), ["4 containers updated"]);
        assert!(sent[0].body.starts_with("h0: web: web/web:latest "));
        assert_eq!(sent[0].body.lines().count(), 4);
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn each_kind_has_its_own_switch() {
        let mut rig = rig();
        let id = rig.source("alpine", "alpine updates");
        let host = rig.host.clone();
        for (os, containers, want) in [
            (true, false, vec!["nas: alpine updates ran"]),
            (false, true, vec!["nas: web updated"]),
            (false, false, vec![]),
        ] {
            rig.kinds(os, containers);
            rig.line(id, "x");
            rig.updated(&host, "web", OLD, NEW);
            assert_eq!(titles(&rig.after(11).await), want, "{os} {containers}");
        }
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn container_updates_share_the_rate_limit() {
        let mut rig = rig();
        let id = rig.source("alpine", "alpine updates");
        let host = rig.host.clone();
        let mut sent = Vec::new();
        for _ in 0..10 {
            rig.line(id, "x");
            sent.extend(rig.after(11).await);
        }
        rig.updated(&host, "web", OLD, NEW);
        rig.updated(&host, "db", OLD, NEW);
        sent.extend(rig.after(11).await);
        assert_eq!(sent.len(), 10);
        rig.after(600).await;
        rig.updated(&host, "web", OLD, NEW);
        assert_eq!(
            rig.after(11).await[0].body,
            "2 container updates not reported (rate limit)\n\
             web: web/web:latest aaaaaaaaaaaa → bbbbbbbbbbbb"
        );
        rig.stop().await;
    }
}
