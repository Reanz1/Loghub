//! The notifier task: follows [`AppState::live`] and sends a message when an
//! update run ends, or when a host's container updates have gone quiet.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use loghub_proto::ImageInfo;
use loghub_tls::Fingerprint;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;

use super::run::{
    Counts, HostUpdates, Limiter, Runs, SourceName, Updates, combined, combined_updates,
};
use super::send::{Message, Sender, client};
use super::{NotifyConfig, QUIET_SECS, is_updates_log, stored};
use crate::crypto::secretbox::SecretBox;
use crate::ingest::LiveEvent;
use crate::now_ms;
use crate::state::AppState;
use crate::store::{self, HostId, PendingUpdate, SourceId, Store};

/// More runs, or hosts with container updates, than this ending together are
/// reported in one message.
const MAX_SEPARATE: usize = 3;
/// How long shutdown waits for sends in flight.
const DRAIN: Duration = Duration::from_secs(3);
/// A pending container update older than this is no longer news.
const STALE_MS: i64 = 60 * 60 * 1000;
/// Sends of one update before it is given up.
const MAX_ATTEMPTS: u32 = 3;
/// Wait after the first failed send; it doubles each time.
const BACKOFF: Duration = Duration::from_secs(60);
/// Wait before firing again after the store failed, and the least time
/// between two reads of everything pending.
const RETRY: Duration = Duration::from_secs(10);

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

type Images = Vec<(SourceId, ImageInfo)>;
/// `(source, image id)` of the updates whose message is being sent.
type InFlight = Arc<Mutex<HashSet<(SourceId, String)>>>;

fn lock(set: &InFlight) -> MutexGuard<'_, HashSet<(SourceId, String)>> {
    set.lock().unwrap_or_else(|e| e.into_inner())
}

/// Records that `images` need not be reported again.
async fn advance(store: Arc<dyn Store>, images: Images) {
    if images.is_empty() {
        return;
    }
    if let Err(e) = store::blocking(store, move |s| s.mark_notified(&images)).await {
        tracing::warn!(error = %e, "notify: cannot record what was reported");
    }
}

/// How the send of a message about container updates ended.
struct Outcome {
    sent: bool,
    hosts: Vec<HostId>,
    images: Images,
}

/// What to record once a message is delivered. Dropped unfinished, the
/// updates stay pending.
struct Done {
    store: Arc<dyn Store>,
    in_flight: InFlight,
    outcomes: mpsc::UnboundedSender<Outcome>,
    hosts: Vec<HostId>,
    images: Images,
}

impl Done {
    async fn finish(self, sent: bool) {
        if sent {
            advance(self.store.clone(), self.images.clone()).await;
        }
        if !self.hosts.is_empty() {
            // Closed only once the notifier stopped.
            let _ = self.outcomes.send(Outcome {
                sent,
                hosts: self.hosts.clone(),
                images: self.images.clone(),
            });
        }
    }
}

impl Drop for Done {
    fn drop(&mut self) {
        let mut set = lock(&self.in_flight);
        for (source, image) in &self.images {
            set.remove(&(*source, image.id.clone()));
        }
    }
}

/// The messages of one firing and where they go. Holds the token: no `Debug`.
struct Batch {
    config: NotifyConfig,
    token: Option<String>,
    messages: Vec<(Message, Done)>,
}

fn images(hosts: &[HostUpdates]) -> Images {
    hosts
        .iter()
        .flat_map(|h| &h.items)
        .map(|u| (u.source, u.to.clone()))
        .collect()
}

struct Notifier {
    store: Arc<dyn Store>,
    secrets: Arc<SecretBox>,
    names: Names,
    /// The inventory may differ from `names`.
    stale: bool,
    runs: Runs,
    updates: Updates,
    in_flight: InFlight,
    outcomes: mpsc::UnboundedSender<Outcome>,
    ended: mpsc::UnboundedReceiver<Outcome>,
    /// Failed sends per `(source, image id)`.
    attempts: HashMap<(SourceId, String), u32>,
    /// When to read everything pending again, and when that last happened.
    rebuild_at: Option<Instant>,
    rebuilt: Option<Instant>,
    /// Nothing fires before this, after a store error.
    retry_at: Option<Instant>,
    limiter: Limiter,
    /// Quiet time as of the last firing. The shortest one until then, so the
    /// first firing comes early enough to read the real value. A lowered
    /// setting applies from the next firing on.
    quiet: Duration,
}

impl Notifier {
    fn new(state: &AppState) -> Notifier {
        let (outcomes, ended) = mpsc::unbounded_channel();
        Notifier {
            outcomes,
            ended,
            attempts: HashMap::new(),
            rebuild_at: None,
            rebuilt: None,
            store: Arc::clone(&state.store),
            secrets: Arc::clone(&state.secrets),
            names: Names::default(),
            stale: true,
            runs: Runs::default(),
            updates: Updates::default(),
            in_flight: InFlight::default(),
            retry_at: None,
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
            Ok(LiveEvent::ContainerUpdated { host, overflow }) => {
                self.updates.push(&host, overflow, Instant::now());
            }
            Ok(LiveEvent::Metrics { .. }) | Err(RecvError::Closed) => {}
            Err(RecvError::Lagged(missed)) => {
                tracing::warn!(missed, "notify: lagged");
                self.stale = true;
                self.runs.mark_lagged();
                self.schedule_rebuild();
            }
        }
    }

    async fn pending(&self, host: Option<HostId>) -> Option<Vec<PendingUpdate>> {
        let read = move |s: &dyn Store| s.pending_updates(host.as_ref());
        match store::blocking(self.store.clone(), read).await {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::warn!(error = %e, "notify: cannot read pending updates");
                None
            }
        }
    }

    /// Asks for a [`rebuild`](Self::rebuild), at most one per [`RETRY`].
    fn schedule_rebuild(&mut self) {
        let now = Instant::now();
        let at = self.rebuilt.map_or(now, |t| (t + RETRY).max(now));
        self.rebuild_at.get_or_insert(at);
    }

    /// Picks up the updates still pending in the store: from before a
    /// restart, or in events that were lost.
    async fn rebuild(&mut self) {
        let now = Instant::now();
        self.rebuild_at = None;
        self.rebuilt = Some(now);
        match self.pending(None).await {
            Some(pending) => {
                for u in pending {
                    self.updates.open(&u.host, now);
                }
            }
            None => self.rebuild_at = Some(now + RETRY),
        }
    }

    /// After a failed send, tries again later, and gives an update up after
    /// [`MAX_ATTEMPTS`].
    async fn on_outcome(&mut self, outcome: Outcome) {
        let mut given_up = Images::new();
        let mut failures = 0;
        for (source, image) in outcome.images {
            let key = (source, image.id.clone());
            if outcome.sent {
                self.attempts.remove(&key);
                continue;
            }
            let n = self.attempts.entry(key.clone()).or_default();
            *n += 1;
            if *n >= MAX_ATTEMPTS {
                self.attempts.remove(&key);
                given_up.push((source, image));
            } else {
                failures = failures.max(*n);
            }
        }
        if !outcome.sent {
            for host in &outcome.hosts {
                self.limiter.host_refund(host);
            }
        }
        if failures > 0 {
            let now = Instant::now();
            let at = now + BACKOFF * (1 << (failures - 1));
            for host in &outcome.hosts {
                self.updates.retry(host, now, at);
            }
        }
        if !given_up.is_empty() {
            tracing::warn!(updates = given_up.len(), "notify: giving up on updates");
            advance(self.store.clone(), given_up).await;
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let next = [
            self.runs.next_deadline(self.quiet),
            self.updates.next_deadline(self.quiet),
        ]
        .into_iter()
        .flatten()
        .min()?;
        Some(self.retry_at.map_or(next, |at| next.max(at)))
    }

    /// Takes `pending`, the updates of the hosts in `due`, leaving out those
    /// being sent. Stale ones are recorded as dealt with.
    async fn take_updates(
        &mut self,
        due: Vec<HostId>,
        mut pending: Vec<PendingUpdate>,
    ) -> Vec<HostUpdates> {
        let in_flight = lock(&self.in_flight).clone();
        pending.retain(|u| !in_flight.contains(&(u.source, u.to.id.clone())));
        let oldest = now_ms().saturating_sub(STALE_MS);
        let (pending, stale): (Vec<_>, Vec<_>) =
            pending.into_iter().partition(|u| u.changed_ms >= oldest);
        let stale = stale.into_iter().map(|u| (u.source, u.to)).collect();
        advance(self.store.clone(), stale).await;

        let mut hosts = Vec::new();
        for id in due {
            let more = self.updates.close(&id);
            let items: Vec<_> = pending.iter().filter(|u| u.host == id).cloned().collect();
            let name = match items.first() {
                Some(u) => Some(u.host_name.clone()),
                None if more > 0 => {
                    if self.stale {
                        self.reload_names().await;
                    }
                    self.names.hosts.get(&id).cloned()
                }
                None => None,
            };
            if let Some(host) = name {
                hosts.push(HostUpdates {
                    id,
                    host,
                    items,
                    more,
                });
            }
        }
        hosts.sort_by(|a, b| a.host.cmp(&b.host));
        hosts
    }

    /// Takes the runs and container updates that are due and turns them into
    /// messages. The settings are read here, so a change applies without a
    /// restart. What ends while notifications (or its kind) are off is
    /// dropped. After a store error nothing is taken, to be tried again.
    async fn fire(&mut self) -> Option<Batch> {
        self.retry_at = None;
        let config = match store::blocking(self.store.clone(), |s| stored(s)).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "notify: cannot read settings");
                self.retry_at = Some(Instant::now() + RETRY);
                return None;
            }
        };
        let secs = config
            .quiet_secs
            .clamp(*QUIET_SECS.start(), *QUIET_SECS.end());
        self.quiet = Duration::from_secs(secs.into());
        let now = Instant::now();
        let due_hosts = self.updates.due(now, self.quiet);
        let mut pending = Vec::new();
        for host in &due_hosts {
            let Some(of_host) = self.pending(Some(host.clone())).await else {
                self.retry_at = Some(now + RETRY);
                return None;
            };
            pending.extend(of_host);
        }
        let mut due = self.runs.take_due(now, self.quiet);
        let mut hosts = self.take_updates(due_hosts, pending).await;
        let enabled = config.enabled && config.complete();
        if !enabled || !config.os_updates {
            due.clear();
        }
        if !enabled || !config.container_updates {
            advance(self.store.clone(), images(&hosts)).await;
            hosts.clear();
        }
        let (mut hosts, capped): (Vec<_>, Vec<_>) = hosts
            .into_iter()
            .partition(|h| !self.limiter.host_full(now, &h.id));
        if !capped.is_empty() {
            self.limiter.skip(Counts {
                runs: 0,
                containers: capped.iter().map(HostUpdates::count).sum(),
            });
            advance(self.store.clone(), images(&capped)).await;
        }
        hosts.sort_by(|a, b| a.host.cmp(&b.host));
        if due.is_empty() && hosts.is_empty() {
            return None;
        }
        if !due.is_empty() && self.stale {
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
        runs.sort_by(|a, b| (&a.name.host, &a.name.source).cmp(&(&b.name.host, &b.name.source)));
        // The updates stay pending.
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
        let of_run = |count, message| (count, message, Images::new(), Vec::new());
        let mut pending = if runs.len() > MAX_SEPARATE {
            vec![of_run(run_count(runs.len()), combined(&runs))]
        } else {
            runs.iter()
                .map(|r| of_run(run_count(1), r.message()))
                .collect()
        };
        if hosts.len() > MAX_SEPARATE {
            let total = hosts.iter().map(HostUpdates::count).sum();
            let message = combined_updates(&hosts);
            let ids = hosts.iter().map(|h| h.id.clone()).collect();
            pending.push((container_count(total), message, images(&hosts), ids));
        } else {
            pending.extend(hosts.iter().map(|h| {
                let one = std::slice::from_ref(h);
                let ids = vec![h.id.clone()];
                (container_count(h.count()), h.message(), images(one), ids)
            }));
        }
        let now = Instant::now();
        let mut messages = Vec::new();
        for (count, mut message, images, ids) in pending {
            match self.limiter.admit(now, count, &mut message) {
                Ok(()) => {
                    lock(&self.in_flight).extend(images.iter().map(|(s, i)| (*s, i.id.clone())));
                    for host in &ids {
                        self.limiter.host_sent(now, host);
                    }
                    let done = Done {
                        outcomes: self.outcomes.clone(),
                        hosts: ids,
                        store: self.store.clone(),
                        in_flight: self.in_flight.clone(),
                        images,
                    };
                    messages.push((message, done));
                }
                Err(first) => {
                    if first {
                        tracing::warn!("notify: rate limit reached; dropping updates");
                    }
                    advance(self.store.clone(), images).await;
                }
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
/// flight [`DRAIN`] to finish. Runs not due yet are lost; container updates
/// stay pending in the store.
async fn run(
    mut n: Notifier,
    mut rx: broadcast::Receiver<LiveEvent>,
    mut stop: oneshot::Receiver<()>,
    mut deliver: impl FnMut(Batch, &mut JoinSet<()>),
) {
    let mut sends = JoinSet::new();
    n.rebuild().await;
    loop {
        let deadline = n.next_deadline();
        let rebuild_at = n.rebuild_at;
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
            () = tokio::time::sleep_until(rebuild_at.unwrap_or_else(Instant::now)),
                if rebuild_at.is_some() => n.rebuild().await,
            // Never closed: the notifier holds a sender itself.
            Some(outcome) = n.ended.recv() => n.on_outcome(outcome).await,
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
        for (message, done) in batch.messages {
            let sender = Sender::with_client(&batch.config, batch.token.clone(), http.clone());
            sends.spawn(async move {
                let result = sender.send(&message).await;
                if let Err(e) = &result {
                    tracing::warn!(service, error = %e, "notify: send failed");
                }
                done.finish(result.is_ok()).await;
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
    use std::cell::Cell;

    use tokio::sync::mpsc;

    use super::*;
    use crate::notify::SETTING;
    use crate::store::{Detect, SqliteStore, StoredLine};

    struct Rig {
        state: AppState,
        host: HostId,
        sent: mpsc::UnboundedReceiver<Message>,
        stop: oneshot::Sender<()>,
        task: JoinHandle<()>,
        /// Frames of images reported so far; each comes later than the last.
        frames: Cell<i64>,
    }

    fn start(state: AppState, host: HostId) -> Rig {
        start_delivering(state, host, true)
    }

    /// `ok`: whether the sends succeed.
    fn start_delivering(state: AppState, host: HostId, ok: bool) -> Rig {
        let (tx, sent) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel();
        let rx = state.live.subscribe();
        let task = tokio::spawn(run(
            Notifier::new(&state),
            rx,
            stopped,
            move |batch, sends| {
                for (m, done) in batch.messages {
                    tx.send(m).unwrap();
                    sends.spawn(done.finish(ok));
                }
            },
        ));
        Rig {
            state,
            host,
            sent,
            stop,
            task,
            frames: Cell::new(0),
        }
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
        start(state, host)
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

        /// Stores one frame of `(name, image digit, version)` and publishes
        /// what changed, as ingest does.
        fn report(&self, host: &HostId, images: &[Image]) {
            self.frames.set(self.frames.get() + 1);
            let sources: Vec<_> = images
                .iter()
                .map(|&(name, digit, version)| SourceInfo {
                    key: format!("docker:{name}"),
                    name: name.into(),
                    kind: SourceKind::Container,
                    stack: None,
                    logs_available: true,
                    unavailable_reason: None,
                    state: SourceState::Running,
                    image: Some(ImageInfo {
                        reference: format!("{name}/{name}:latest"),
                        id: format!("sha256:{}", digit.to_string().repeat(64)),
                        version: version.map(Into::into),
                    }),
                })
                .collect();
            let detect = Detect {
                now_ms: now_ms() + self.frames.get() * 61_000,
                ..Detect::default()
            };
            let got = self
                .state
                .store
                .upsert_sources_detect(host, &sources, &detect)
                .unwrap();
            if !got.updates.is_empty() {
                self.state.publish(LiveEvent::ContainerUpdated {
                    host: host.clone(),
                    overflow: got.overflow,
                });
            }
        }

        fn pending(&self) -> usize {
            self.state.store.pending_updates(None).unwrap().len()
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

    type Image = (&'static str, char, Option<&'static str>);
    const WEB_A: Image = ("web", 'a', None);
    const WEB_B: Image = ("web", 'b', None);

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
                frames: Cell::new(0),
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
        rig.report(
            &host,
            &[
                ("web", 'a', Some("1.0")),
                ("db", 'a', None),
                ("app", 'a', Some("1")),
            ],
        );
        rig.report(&host, &[("web", 'b', Some("1.1"))]);
        assert_eq!(rig.after(9).await, []);
        rig.report(&host, &[("db", 'b', Some("16"))]);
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
        assert_eq!(rig.pending(), 0);

        // Updated twice before sending: from the first image to the last.
        // An unchanged version label says nothing, so the ids do.
        rig.report(&host, &[("app", 'b', Some("1"))]);
        rig.report(&host, &[("app", 'c', Some("1"))]);
        let sent = rig.after(11).await;
        assert_eq!(titles(&sent), ["nas: app updated"]);
        assert_eq!(
            sent[0].body,
            "app: app/app:latest aaaaaaaaaaaa → cccccccccccc"
        );
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_rollback_within_the_window_sends_nothing() {
        let mut rig = rig();
        let host = rig.host.clone();
        rig.report(&host, &[WEB_A]);
        rig.report(&host, &[WEB_B]);
        rig.report(&host, &[WEB_A]);
        assert_eq!(rig.pending(), 0);
        assert_eq!(rig.after(3600).await, []);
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
            rig.report(&host, &[WEB_A]);
            rig.report(&host, &[WEB_B]);
        }
        let sent = rig.after(11).await;
        assert_eq!(titles(&sent), ["4 containers updated"]);
        assert!(sent[0].body.starts_with("h0: web: web/web:latest "));
        assert_eq!(sent[0].body.lines().count(), 4);
        assert_eq!(rig.pending(), 0);
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn each_kind_has_its_own_switch() {
        let mut rig = rig();
        let id = rig.source("alpine", "alpine updates");
        let host = rig.host.clone();
        rig.report(&host, &[WEB_A]);
        for (os, containers, image, want) in [
            (true, false, WEB_B, vec!["nas: alpine updates ran"]),
            (false, true, WEB_A, vec!["nas: web updated"]),
            (false, false, WEB_B, vec![]),
        ] {
            rig.kinds(os, containers);
            rig.line(id, "x");
            rig.report(&host, &[image]);
            assert_eq!(titles(&rig.after(11).await), want, "{os} {containers}");
            // Sent or deliberately not: never again.
            assert_eq!(rig.pending(), 0, "{os} {containers}");
        }
        settings(&rig.state, false);
        rig.report(&host, &[WEB_A]);
        assert_eq!(rig.after(11).await, []);
        assert_eq!(rig.pending(), 0);
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn container_updates_share_the_rate_limit() {
        let mut rig = rig();
        let id = rig.source("alpine", "alpine updates");
        let host = rig.host.clone();
        rig.report(&host, &[WEB_A, ("db", 'a', None)]);
        let mut sent = Vec::new();
        for _ in 0..10 {
            rig.line(id, "x");
            sent.extend(rig.after(11).await);
        }
        rig.report(&host, &[WEB_B, ("db", 'b', None)]);
        sent.extend(rig.after(11).await);
        assert_eq!(sent.len(), 10);
        assert_eq!(rig.pending(), 0);
        rig.after(600).await;
        rig.report(&host, &[WEB_A]);
        assert_eq!(
            rig.after(11).await[0].body,
            "2 container updates not reported (rate limit)\n\
             web: web/web:latest bbbbbbbbbbbb → aaaaaaaaaaaa"
        );
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn updates_over_the_host_limit_are_counted() {
        let mut rig = rig();
        let host = rig.host.clone();
        rig.state.publish(LiveEvent::ContainerUpdated {
            host: host.clone(),
            overflow: 3,
        });
        assert_eq!(
            rig.after(11).await,
            [Message {
                title: "nas: 3 containers updated".into(),
                body: "3 more updates not shown".into(),
                errors: false,
                containers: true,
            }]
        );
        rig.report(&host, &[WEB_A]);
        rig.report(&host, &[WEB_B]);
        rig.state
            .publish(LiveEvent::ContainerUpdated { host, overflow: 1 });
        let sent = rig.after(11).await;
        assert_eq!(titles(&sent), ["nas: 2 containers updated"]);
        assert!(
            sent[0].body.ends_with("\n1 more update not shown"),
            "{sent:?}"
        );
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn names_cannot_disguise_a_title() {
        let mut rig = rig();
        let host = rig
            .state
            .store
            .create_standalone_host("n\u{202e}a\u{200b}s\u{2066}2")
            .unwrap();
        let name = "w\u{feff}e\u{202a}b";
        rig.report(&host, &[(name, 'a', None)]);
        rig.report(&host, &[(name, 'b', None)]);
        assert_eq!(titles(&rig.after(11).await), ["nas2: web updated"]);
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn updates_lost_to_a_lag_are_read_from_the_store() {
        let mut rig = rig();
        let host = rig.host.clone();
        rig.report(&host, &[WEB_A]);
        rig.after(1).await;
        rig.report(&host, &[WEB_B]);
        // Pushes the update event out of the channel before it is read.
        for _ in 0..=crate::state::LIVE_CAPACITY {
            rig.state.publish(LiveEvent::InventoryChanged);
        }
        // The second read of the store waits out the first one.
        assert_eq!(titles(&rig.after(25).await), ["nas: web updated"]);
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn reads_after_lags_are_debounced() {
        let state = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
        let mut n = Notifier::new(&state);
        let start = Instant::now();
        n.rebuild().await;
        for _ in 0..3 {
            tokio::time::advance(Duration::from_secs(2)).await;
            n.on_event(Err(RecvError::Lagged(1))).await;
            assert_eq!(n.rebuild_at, Some(start + RETRY));
        }
        tokio::time::advance(RETRY * 3).await;
        n.rebuild().await;
        assert_eq!(n.rebuild_at, None);
        tokio::time::advance(RETRY * 2).await;
        n.on_event(Err(RecvError::Lagged(1))).await;
        assert_eq!(n.rebuild_at, Some(Instant::now()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_gets_two_container_messages_per_window() {
        let mut rig = rig();
        let host = rig.host.clone();
        rig.report(&host, &[WEB_A]);
        for (image, sent) in [(WEB_B, 1), (WEB_A, 1), (WEB_B, 0)] {
            rig.report(&host, &[image]);
            assert_eq!(rig.after(11).await.len(), sent);
            assert_eq!(rig.pending(), 0);
        }
        // Another host is not held back, and tells what was left out.
        let other = rig.state.store.create_standalone_host("pi").unwrap();
        rig.report(&other, &[WEB_A]);
        rig.report(&other, &[WEB_B]);
        let sent = rig.after(11).await;
        assert_eq!(titles(&sent), ["pi: web updated"]);
        assert!(
            sent[0]
                .body
                .starts_with("1 container update not reported (rate limit)\n"),
            "{sent:?}"
        );
        rig.after(600).await;
        rig.report(&host, &[WEB_A]);
        assert_eq!(titles(&rig.after(11).await), ["nas: web updated"]);
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_pending_update_survives_a_restart_and_is_sent_once() {
        let dir = std::env::temp_dir().join(format!("loghub-pending-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let open = || {
            let store = SqliteStore::open(dir.join("loghub.db")).unwrap();
            AppState::for_tests(Arc::new(store))
        };

        let state = open();
        settings(&state, true);
        let host = state.store.create_standalone_host("nas").unwrap();
        let mut rig = start(state, host.clone());
        rig.report(&host, &[WEB_A]);
        rig.report(&host, &[WEB_B]);
        assert_eq!(rig.after(1).await, []);
        rig.stop().await;

        let mut rig = start(open(), host.clone());
        assert_eq!(titles(&rig.after(11).await), ["nas: web updated"]);
        rig.stop().await;

        let mut rig = start(open(), host);
        assert_eq!(rig.after(3600).await, []);
        rig.stop().await;
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_stale_pending_update_is_dropped() {
        let state = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
        settings(&state, true);
        let host = state.store.create_standalone_host("nas").unwrap();
        let mut rig = start(state, host.clone());
        // Reported two hours in the past, before this notifier saw anything.
        rig.frames.set(-120);
        rig.report(&host, &[WEB_A]);
        rig.report(&host, &[WEB_B]);
        assert_eq!(rig.pending(), 1);
        assert_eq!(rig.after(11).await, []);
        assert_eq!(rig.pending(), 0);
        rig.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_send_is_retried_with_backoff_then_given_up() {
        let state = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
        settings(&state, true);
        let host = state.store.create_standalone_host("nas").unwrap();
        let mut rig = start_delivering(state, host.clone(), false);
        rig.report(&host, &[WEB_A]);
        rig.report(&host, &[WEB_B]);
        assert_eq!(rig.after(11).await.len(), 1);
        assert_eq!(rig.after(58).await, []);
        assert_eq!(rig.pending(), 1);
        assert_eq!(rig.after(5).await.len(), 1);
        assert_eq!(rig.after(115).await, []);
        assert_eq!(rig.pending(), 1);
        assert_eq!(rig.after(10).await.len(), 1);
        assert_eq!(rig.pending(), 0);
        assert_eq!(rig.after(3600).await, []);
        rig.stop().await;
    }
}
