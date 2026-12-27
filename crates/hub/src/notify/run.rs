//! Groups the lines of an update log into runs, and container image updates
//! into one batch per host. Pure: the caller passes the time in, so nothing
//! here sleeps.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use loghub_proto::Level;
use tokio::time::Instant;

use super::send::Message;
use crate::store::{HostId, PendingUpdate, SourceId, StoredLine};
use crate::text::clean;

/// A run is reported after this long even if lines keep coming.
pub const MAX_RUN: Duration = Duration::from_secs(15 * 60);
/// Lines stamped longer ago than this when they arrive are backfill, not news.
///
/// A collector stamps followed lines with the time it read them, except on
/// first sight of a file: then it sends the file's recent end stamped with
/// the file's mtime. So a newly enrolled collector does not report old runs,
/// and neither do lines that waited out a long hub outage. A run that ended
/// within the last 15 minutes is still reported. The stamp is the collector's
/// clock: a guest more than 15 minutes behind the hub is never reported.
pub const BACKFILL_MS: i64 = 15 * 60 * 1000;
const TAIL_LINES: usize = 5;
const TAIL_CHARS: usize = 200;
/// ntfy turns a longer message into an attachment.
const MAX_BODY_BYTES: usize = 4000;
/// Longest name, version or image reference shown in a message.
const NAME_CHARS: usize = 80;
/// Most containers listed for one host.
const MAX_ITEMS: usize = 50;
/// At most this many messages per [`RATE_WINDOW`]: a collector that invents
/// update logs must not flood the owner's server.
pub const RATE_LIMIT: usize = 10;
pub const RATE_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Of those, at most this many report one host's container updates.
pub const HOST_RATE_LIMIT: usize = 2;
const LAGGED_NOTE: &str = "Some lines may be missing.";

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn counts(lines: usize, errors: usize) -> String {
    let mut out = format!("{lines} new line{}", plural(lines));
    if errors > 0 {
        out += &format!(", {errors} error{}", plural(errors));
    }
    out
}

/// Cuts `body` to [`MAX_BODY_BYTES`] on a character boundary.
fn clamp_body(mut body: String) -> String {
    let mut end = MAX_BODY_BYTES.min(body.len());
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    body.truncate(end);
    body
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceName {
    pub host: String,
    pub source: String,
}

/// One update run of one source.
#[derive(Debug)]
pub struct Run {
    pub name: SourceName,
    pub lines: usize,
    pub errors: usize,
    /// The last lines, oldest first.
    pub tail: VecDeque<String>,
    /// The notifier missed events while this run was open.
    pub lagged: bool,
    started: Instant,
    last: Instant,
}

impl Run {
    fn deadline(&self, quiet: Duration) -> Instant {
        (self.last + quiet).min(self.started + MAX_RUN)
    }

    pub fn message(&self) -> Message {
        let mut body = counts(self.lines, self.errors);
        body += "\n";
        if self.lagged {
            body += LAGGED_NOTE;
            body += "\n";
        }
        for line in &self.tail {
            body += "\n";
            body += line;
        }
        Message {
            title: format!(
                "{}: {} ran",
                short(&self.name.host),
                short(&self.name.source)
            ),
            body: clamp_body(body),
            errors: self.errors > 0,
            containers: false,
        }
    }
}

/// One message listing several runs, for when many end at once.
pub fn combined(runs: &[Run]) -> Message {
    let mut body = String::new();
    if runs.iter().any(|r| r.lagged) {
        body += LAGGED_NOTE;
        body += "\n";
    }
    let lines = runs.iter().map(|r| {
        format!(
            "{}: {}: {}\n",
            short(&r.name.host),
            short(&r.name.source),
            counts(r.lines, r.errors)
        )
    });
    push_lines(&mut body, lines, runs.len());
    Message {
        title: format!("{} update run{}", runs.len(), plural(runs.len())),
        body: body.trim_end().to_string(),
        errors: runs.iter().any(|r| r.errors > 0),
        containers: false,
    }
}

fn short(t: &str) -> String {
    clean(t, NAME_CHARS)
}

/// Appends `lines` (`total` of them) while they fit, then says how many did
/// not.
fn push_lines(body: &mut String, lines: impl Iterator<Item = String>, total: usize) {
    for (i, line) in lines.enumerate() {
        // Leaves room for the closing line and a rate limit prefix.
        if body.len() + line.len() > MAX_BODY_BYTES - 200 {
            *body += &format!("and {} more", total - i);
            break;
        }
        *body += &line;
    }
}

fn short_id(id: &str) -> String {
    id.strip_prefix("sha256:")
        .unwrap_or(id)
        .chars()
        .take(12)
        .collect()
}

/// `name: reference old → new`. Version labels when both are known and tell
/// the two apart, else short image ids.
fn update_line(u: &PendingUpdate) -> String {
    let (old, new) = match (&u.from.version, &u.to.version) {
        (Some(old), Some(new)) if old != new => (short(old), short(new)),
        _ => (short_id(&u.from.id), short_id(&u.to.id)),
    };
    format!(
        "{}: {} {old} → {new}",
        short(&u.name),
        short(&u.to.reference)
    )
}

/// The pending container updates of one host.
#[derive(Debug)]
pub struct HostUpdates {
    pub id: HostId,
    pub host: String,
    /// One per source.
    pub items: Vec<PendingUpdate>,
    /// Updates over the host's limit, which are not listed.
    pub more: usize,
}

impl HostUpdates {
    pub fn count(&self) -> usize {
        self.items.len() + self.more
    }

    /// Updates counted but not listed.
    fn hidden(&self) -> usize {
        self.items.len().saturating_sub(MAX_ITEMS) + self.more
    }

    fn lines(&self) -> impl Iterator<Item = String> {
        self.items.iter().take(MAX_ITEMS).map(update_line)
    }

    pub fn message(&self) -> Message {
        let host = short(&self.host);
        let title = match (self.items.first(), self.count()) {
            (Some(u), 1) => format!("{host}: {} updated", short(&u.name)),
            (_, n) => format!("{host}: {n} container{} updated", plural(n)),
        };
        let mut body = String::new();
        let shown = self.items.len().min(MAX_ITEMS);
        push_lines(&mut body, self.lines().map(|l| l + "\n"), shown);
        updates_message(title, body, self.hidden())
    }
}

fn updates_message(title: String, mut body: String, hidden: usize) -> Message {
    if hidden > 0 {
        if !body.is_empty() && !body.ends_with('\n') {
            body += "\n";
        }
        body += &format!("{hidden} more update{} not shown", plural(hidden));
    }
    Message {
        title,
        body: body.trim_end().to_string(),
        errors: false,
        containers: true,
    }
}

/// One message listing the updates of several hosts.
pub fn combined_updates(hosts: &[HostUpdates]) -> Message {
    let total: usize = hosts.iter().map(HostUpdates::count).sum();
    let shown = hosts.iter().map(|h| h.items.len().min(MAX_ITEMS)).sum();
    let lines = hosts.iter().flat_map(|h| {
        let host = short(&h.host);
        h.lines().map(move |l| format!("{host}: {l}\n"))
    });
    let mut body = String::new();
    push_lines(&mut body, lines, shown);
    updates_message(
        format!("{total} containers updated"),
        body,
        hosts.iter().map(HostUpdates::hidden).sum(),
    )
}

#[derive(Debug)]
struct Window {
    more: usize,
    started: Instant,
    last: Instant,
    /// Not before this, after a failed send.
    hold: Option<Instant>,
}

impl Window {
    fn deadline(&self, quiet: Duration) -> Instant {
        let end = (self.last + quiet).min(self.started + MAX_RUN);
        self.hold.map_or(end, |at| end.max(at))
    }
}

/// The hosts with container updates waiting for them to go quiet. What was
/// updated is read from the store when a window ends.
#[derive(Debug, Default)]
pub struct Updates(HashMap<HostId, Window>);

impl Updates {
    fn window(&mut self, host: &HostId, now: Instant) -> &mut Window {
        self.0.entry(host.clone()).or_insert_with(|| Window {
            more: 0,
            started: now,
            last: now,
            hold: None,
        })
    }

    /// Notes updates of `host` seen at `now`, `more` of them over its limit.
    pub fn push(&mut self, host: &HostId, more: usize, now: Instant) {
        let window = self.window(host, now);
        window.last = now;
        window.more += more;
    }

    /// Opens a window for `host` unless one is open.
    pub fn open(&mut self, host: &HostId, now: Instant) {
        self.window(host, now);
    }

    /// Opens or holds the window of `host` so it ends no earlier than `at`.
    pub fn retry(&mut self, host: &HostId, now: Instant, at: Instant) {
        let window = self.window(host, now);
        window.hold = Some(window.hold.map_or(at, |held| held.max(at)));
    }

    pub fn next_deadline(&self, quiet: Duration) -> Option<Instant> {
        self.0.values().map(|w| w.deadline(quiet)).min()
    }

    /// The hosts whose window has ended.
    pub fn due(&self, now: Instant, quiet: Duration) -> Vec<HostId> {
        self.0
            .iter()
            .filter(|(_, w)| w.deadline(quiet) <= now)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Closes the window of `host`, returning its count over the limit.
    pub fn close(&mut self, host: &HostId) -> usize {
        self.0.remove(host).map_or(0, |w| w.more)
    }
}

/// What a message reports, or what was left out: update runs and container
/// updates.
#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    pub runs: usize,
    pub containers: usize,
}

impl Counts {
    fn note(self) -> Option<String> {
        let part = |n: usize, what: &str| (n > 0).then(|| format!("{n} {what}{}", plural(n)));
        let parts: Vec<String> = [
            part(self.runs, "update run"),
            part(self.containers, "container update"),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!parts.is_empty()).then(|| format!("{} not reported (rate limit)", parts.join(" and ")))
    }
}

/// Sliding window over the messages sent.
#[derive(Debug, Default)]
pub struct Limiter {
    sent: VecDeque<Instant>,
    /// Dropped since the last message that was let through.
    dropped: Counts,
    /// When each host's container updates were last sent.
    hosts: HashMap<HostId, VecDeque<Instant>>,
}

impl Limiter {
    /// Whether `host` had its share of container messages at `now`.
    pub fn host_full(&mut self, now: Instant, host: &HostId) -> bool {
        self.hosts.get_mut(host).is_some_and(|sent| {
            while sent.front().is_some_and(|&t| now - t >= RATE_WINDOW) {
                sent.pop_front();
            }
            sent.len() >= HOST_RATE_LIMIT
        })
    }

    /// Counts a container message about `host`.
    pub fn host_sent(&mut self, now: Instant, host: &HostId) {
        self.hosts.entry(host.clone()).or_default().push_back(now);
    }

    /// Takes back the last count of `host`: its message was not delivered.
    pub fn host_refund(&mut self, host: &HostId) {
        if let Some(sent) = self.hosts.get_mut(host) {
            sent.pop_back();
        }
    }

    /// Notes what is left out of a message.
    pub fn skip(&mut self, count: Counts) {
        self.dropped.runs += count.runs;
        self.dropped.containers += count.containers;
    }

    /// Lets `message`, which reports `count`, through at `now`, telling it
    /// about what was dropped before it. `Err` when over the limit; true for
    /// the first drop since a message got through.
    pub fn admit(
        &mut self,
        now: Instant,
        count: Counts,
        message: &mut Message,
    ) -> Result<(), bool> {
        while self.sent.front().is_some_and(|&t| now - t >= RATE_WINDOW) {
            self.sent.pop_front();
        }
        if self.sent.len() >= RATE_LIMIT {
            let first = self.dropped.note().is_none();
            self.skip(count);
            return Err(first);
        }
        self.sent.push_back(now);
        if let Some(note) = std::mem::take(&mut self.dropped).note() {
            message.body = clamp_body(format!("{note}\n{}", message.body));
        }
        Ok(())
    }
}

/// The runs in progress.
#[derive(Debug, Default)]
pub struct Runs(HashMap<SourceId, Run>);

impl Runs {
    /// Adds a batch received at `now` (`now_ms` on the wall clock). Backfill
    /// is ignored and does not restart the quiet time.
    pub fn push(
        &mut self,
        source: SourceId,
        name: &SourceName,
        lines: &[StoredLine],
        now: Instant,
        now_ms: i64,
    ) {
        let fresh = lines
            .iter()
            .filter(|l| l.ts_ms >= now_ms.saturating_sub(BACKFILL_MS));
        for line in fresh {
            let run = self.0.entry(source).or_insert_with(|| Run {
                name: name.clone(),
                lines: 0,
                errors: 0,
                tail: VecDeque::new(),
                lagged: false,
                started: now,
                last: now,
            });
            run.last = now;
            run.lines += 1;
            run.errors += usize::from(line.level == Level::Error);
            if run.tail.len() == TAIL_LINES {
                run.tail.pop_front();
            }
            // Tabs are control characters too, but they separate words.
            run.tail
                .push_back(clean(&line.text.replace('\t', " "), TAIL_CHARS));
        }
    }

    /// Notes that events were lost while the open runs were collecting.
    pub fn mark_lagged(&mut self) {
        for run in self.0.values_mut() {
            run.lagged = true;
        }
    }

    /// When the next run ends, if one is in progress.
    pub fn next_deadline(&self, quiet: Duration) -> Option<Instant> {
        self.0.values().map(|r| r.deadline(quiet)).min()
    }

    /// Removes and returns the runs that have ended.
    pub fn take_due(&mut self, now: Instant, quiet: Duration) -> Vec<(SourceId, Run)> {
        let due: Vec<SourceId> = self
            .0
            .iter()
            .filter(|(_, r)| r.deadline(quiet) <= now)
            .map(|(&id, _)| id)
            .collect();
        due.iter()
            .filter_map(|&id| self.0.remove(&id).map(|r| (id, r)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use loghub_proto::Stream;

    use super::*;

    const QUIET: Duration = Duration::from_secs(60);
    const NOW_MS: i64 = 1_800_000_000_000;
    const ID: SourceId = SourceId(1);

    fn name() -> SourceName {
        SourceName {
            host: "nas".into(),
            source: "alpine updates".into(),
        }
    }

    fn line(text: &str, level: Level, ts_ms: i64) -> StoredLine {
        StoredLine {
            id: 1,
            source_id: ID,
            ts_ms,
            level,
            stream: Stream::File,
            text: text.into(),
        }
    }

    fn info(text: &str) -> StoredLine {
        line(text, Level::Info, NOW_MS)
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn fires_after_the_quiet_time_and_resets() {
        let t = Instant::now();
        let mut runs = Runs::default();
        assert_eq!(runs.next_deadline(QUIET), None);
        runs.push(ID, &name(), &[info("a")], t, NOW_MS);
        runs.push(ID, &name(), &[info("b")], t + secs(30), NOW_MS);
        assert!(runs.take_due(t + secs(89), QUIET).is_empty());
        assert_eq!(runs.next_deadline(QUIET), Some(t + secs(90)));
        let due = runs.take_due(t + secs(90), QUIET);
        assert_eq!(due.len(), 1);
        assert_eq!(
            due[0].1.message(),
            Message {
                title: "nas: alpine updates ran".into(),
                body: "2 new lines\n\na\nb".into(),
                errors: false,
                containers: false,
            }
        );
        assert!(runs.take_due(t + secs(200), QUIET).is_empty());
        assert_eq!(runs.next_deadline(QUIET), None);
    }

    #[test]
    fn a_run_is_capped_at_15_minutes() {
        let t = Instant::now();
        let mut runs = Runs::default();
        for i in 0..30 {
            runs.push(ID, &name(), &[info("x")], t + secs(i * 30), NOW_MS);
        }
        assert!(runs.take_due(t + MAX_RUN - secs(1), QUIET).is_empty());
        assert_eq!(runs.next_deadline(QUIET), Some(t + MAX_RUN));
        assert_eq!(runs.take_due(t + MAX_RUN, QUIET)[0].1.lines, 30);
    }

    #[test]
    fn errors_are_counted_and_the_tail_is_bounded() {
        let t = Instant::now();
        let mut runs = Runs::default();
        let long = "é".repeat(300);
        let mut lines = vec![line("E: broken", Level::Error, NOW_MS)];
        lines.extend((0..5).map(|i| info(&format!("l{i}"))));
        lines.push(info(&long));
        runs.push(ID, &name(), &lines, t, NOW_MS);
        let (_, run) = runs.take_due(t + QUIET, QUIET).remove(0);
        assert_eq!((run.lines, run.errors), (7, 1));
        let cut = "é".repeat(200);
        assert_eq!(run.tail, ["l1", "l2", "l3", "l4", cut.as_str()]);
        let m = run.message();
        assert!(m.errors);
        assert!(m.body.starts_with("7 new lines, 1 error\n\nl1\n"));
    }

    #[test]
    fn old_backfill_is_ignored() {
        let t = Instant::now();
        let mut runs = Runs::default();
        let old = line("old", Level::Error, NOW_MS - BACKFILL_MS - 1);
        runs.push(ID, &name(), std::slice::from_ref(&old), t, NOW_MS);
        assert_eq!(runs.next_deadline(QUIET), None);

        runs.push(ID, &name(), &[info("new")], t, NOW_MS);
        // Backfill neither counts nor restarts the quiet time.
        runs.push(ID, &name(), &[old], t + secs(50), NOW_MS);
        let (_, run) = runs.take_due(t + QUIET, QUIET).remove(0);
        assert_eq!((run.lines, run.errors), (1, 0));
    }

    #[test]
    fn body_lines_carry_no_bidi_or_control_characters() {
        let t = Instant::now();
        let mut runs = Runs::default();
        let dirty = info("a\tb \u{202e}c\u{2066}d\u{200b}\u{1b}");
        runs.push(ID, &name(), &[dirty], t, NOW_MS);
        let (_, run) = runs.take_due(t + QUIET, QUIET).remove(0);
        assert_eq!(run.message().body, "1 new line\n\na b cd");
    }
}
