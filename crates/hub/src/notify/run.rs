//! Groups the lines of an update log into runs. Pure: the caller passes the
//! time in, so nothing here sleeps.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use loghub_proto::Level;
use tokio::time::Instant;

use super::send::Message;
use crate::store::{SourceId, StoredLine};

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
    started: Instant,
    last: Instant,
}

impl Run {
    fn deadline(&self, quiet: Duration) -> Instant {
        (self.last + quiet).min(self.started + MAX_RUN)
    }

    pub fn message(&self) -> Message {
        let s = |n: usize| if n == 1 { "" } else { "s" };
        let mut body = format!("{} new line{}", self.lines, s(self.lines));
        if self.errors > 0 {
            body += &format!(", {} error{}", self.errors, s(self.errors));
        }
        body += "\n";
        for line in &self.tail {
            body += "\n";
            body += line;
        }
        Message {
            title: format!("{}: {} ran", self.name.host, self.name.source),
            body,
            errors: self.errors > 0,
        }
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
                started: now,
                last: now,
            });
            run.last = now;
            run.lines += 1;
            run.errors += usize::from(line.level == Level::Error);
            if run.tail.len() == TAIL_LINES {
                run.tail.pop_front();
            }
            run.tail
                .push_back(line.text.chars().take(TAIL_CHARS).collect());
        }
    }

    /// When the next run ends, if one is in progress.
    pub fn next_deadline(&self, quiet: Duration) -> Option<Instant> {
        self.0.values().map(|r| r.deadline(quiet)).min()
    }

    /// Removes and returns the runs that have ended.
    pub fn take_due(&mut self, now: Instant, quiet: Duration) -> Vec<Run> {
        let due: Vec<SourceId> = self
            .0
            .iter()
            .filter(|(_, r)| r.deadline(quiet) <= now)
            .map(|(&id, _)| id)
            .collect();
        due.iter().filter_map(|id| self.0.remove(id)).collect()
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
            due[0].message(),
            Message {
                title: "nas: alpine updates ran".into(),
                body: "2 new lines\n\na\nb".into(),
                errors: false,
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
        assert_eq!(runs.take_due(t + MAX_RUN, QUIET)[0].lines, 30);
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
        let run = runs.take_due(t + QUIET, QUIET).remove(0);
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
        let run = runs.take_due(t + QUIET, QUIET).remove(0);
        assert_eq!((run.lines, run.errors), (1, 0));
    }
}
